//! `RoomService` + `DatagramTransport` on iroh.
//!
//! Topology is a star: every guest holds one QUIC connection to the host
//! (direct after hole punching, otherwise through our iroh-relay). The host
//! forwards chat and voice datagrams between guests.
//!
//! Host admission (in order): hub `peerToken` bound to the guest's
//! TLS-authenticated endpoint id, ban list, room size, password proof with a
//! per-endpoint attempt limit.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use iroh::endpoint::{presets, Builder, Connection, Incoming, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey};
use lc_accounts::Secret;
use lc_http::{Downloader, Route};
use lc_runtime::{ProgressSink, SettingsStore};
use lc_types::room::{InstanceSig, PathKind, Peer, RoomAuthMode, RoomKind, RoomRole, RoomState};
use lc_types::voice::ChatMessage;
use lc_types::{AppError, AppResult, ErrorCode, InstanceId, RoomId};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::code::{join_link, parse_code};
use crate::contract::{DatagramTransport, RoomObserver, RoomService};
use crate::control;
use crate::env::{Identity, RoomEnv};
use crate::hub::{CreateRoomReq, HubClient};
use crate::lan::{self, LanSeen};
use crate::proto::{
    ControlMsg, PackReply, StreamOpen, VoiceHeader, ALPN, PACK_VERSION, PROTOCOL_VERSION,
};
use crate::servers;
use crate::wire::{self, MAX_LINE, MAX_OPEN_LINE};

/// Hook to adjust the iroh endpoint builder (tests: trust a self-signed relay,
/// add address lookups). Applied after the defaults.
pub type EndpointTweak = Arc<dyn Fn(Builder) -> Builder + Send + Sync>;

/// Datagram payload cap. Every QUIC path carries at least 1200-byte packets,
/// so a payload this size always fits the host's forward to any other guest
/// (whose path a sender cannot see). Opus voice frames are far smaller.
const MAX_DATAGRAM: usize = 1024;
const MAX_CHAT_CHARS: usize = 500;
const MAX_NAME_CHARS: usize = 32;
const PATH_POLL: Duration = Duration::from_secs(2);
/// How often the host re-checks its LAN world.
const WORLD_POLL: Duration = Duration::from_secs(3);
/// Failed checks in a row before the world counts as closed.
const WORLD_MISSES: u8 = 2;
const DGRAM_QUEUE: usize = 256;
/// Maximum early control lines accepted before the initial Welcome.
const CONTROL_QUEUE: usize = 256;
/// Wrong passwords per endpoint before the host starts refusing it.
const MAX_PASSWORD_FAILS: u32 = 5;
/// First lockout after `MAX_PASSWORD_FAILS`; doubles on every further failure.
const PASSWORD_BACKOFF: Duration = Duration::from_secs(30);
const PASSWORD_BACKOFF_MAX: Duration = Duration::from_secs(3600);
/// Largest host pack (`.mrpack`) the host sends and a guest accepts.
const MAX_PACK_BYTES: u64 = 500 * 1024 * 1024;
/// How long a guest waits for the host to export its pack.
const PACK_REPLY_TIMEOUT: Duration = Duration::from_secs(600);

/// Kick / reject reasons on the wire (`ControlMsg::Kick::reason`).
pub mod reasons {
    pub const BAD_PASSWORD: &str = "bad_password";
    pub const BAD_TOKEN: &str = "bad_token";
    pub const BANNED: &str = "banned";
    pub const RATE_LIMITED: &str = "rate_limited";
    pub const ROOM_FULL: &str = "room_full";
    pub const PROTOCOL: &str = "protocol";
    pub const KICKED: &str = "kicked";
    pub const SLOW: &str = "slow";
    pub const CLOSED: &str = "closed";
}

#[derive(Clone)]
pub struct P2pConfig {
    /// Relay URLs used instead of the ones returned by hub (tests, self-hosting).
    /// An empty list disables relays (direct connections only).
    pub relay_override: Option<Vec<String>>,
    /// Limit for the `Hello` / `Welcome` handshake.
    pub hello_timeout: Duration,
    /// Limit for reaching the host.
    pub connect_timeout: Duration,
    /// Limit for resolving the local player (`RoomEnv::identity`; Yggdrasil
    /// accounts validate / refresh tokens over the network).
    pub identity_timeout: Duration,
    /// Limit for binding the endpoint and (with relays) reaching a home relay.
    pub online_timeout: Duration,
    /// Including the host.
    pub max_peers: u32,
    /// Listen for / send LAN multicast announcements (off in tests).
    pub lan_multicast: bool,
    pub endpoint_tweak: Option<EndpointTweak>,
}

impl Default for P2pConfig {
    fn default() -> Self {
        Self {
            relay_override: None,
            hello_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(30),
            identity_timeout: Duration::from_secs(30),
            online_timeout: Duration::from_secs(20),
            max_peers: 8,
            lan_multicast: true,
            endpoint_tweak: None,
        }
    }
}

impl fmt::Debug for P2pConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("P2pConfig")
            .field("relay_override", &self.relay_override)
            .field("hello_timeout", &self.hello_timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("identity_timeout", &self.identity_timeout)
            .field("online_timeout", &self.online_timeout)
            .field("max_peers", &self.max_peers)
            .field("lan_multicast", &self.lan_multicast)
            .field("endpoint_tweak", &self.endpoint_tweak.is_some())
            .finish()
    }
}

struct PeerEntry {
    peer: Peer,
    /// `None` for peers we only know from the host's `Welcome` (guest side).
    conn: Option<Connection>,
    /// Control stream writer (bounded).
    tx: Option<control::Sender>,
    /// Host side, yggdrasil rooms: normalised uuid from the verified peer token.
    ban_uuid: Option<String>,
}

#[derive(Default)]
struct Peers {
    /// Welcome order: host first, then guests by join time (voice speaker index).
    order: Vec<String>,
    map: BTreeMap<String, PeerEntry>,
}

struct HostCtx {
    hub: HubClient,
    host_token: Secret,
    password: Option<Secret>,
    /// Game rooms: current LAN port of the hosted world (`None` until the
    /// world is opened to LAN, or after it closed). `None` for voice rooms.
    world: Option<watch::Sender<Option<u16>>>,
    /// Endpoint ids and (yggdrasil rooms) profile uuids kicked from this room.
    banned: StdMutex<HashSet<String>>,
    /// Wrong password attempts per endpoint id: (count, last failure).
    pw_fails: StdMutex<HashMap<String, (u32, Instant)>>,
    /// Game rooms: the hosted instance (pack export source).
    instance: Option<InstanceId>,
    /// Pack exported for guests, once per room; deleted when the room ends.
    pack: tokio::sync::Mutex<Option<PackFile>>,
}

#[derive(Clone)]
struct PackFile {
    path: PathBuf,
    size: u64,
    sha256: String,
}

/// Inputs of `start_hosting`, shared by game and voice rooms.
struct Hosting {
    hub: HubClient,
    me: Identity,
    kind: RoomKind,
    sig: Option<InstanceSig>,
    auth_mode: RoomAuthMode,
    password: Option<Secret>,
    /// Game rooms: hosted instance and its LAN port if already open.
    game: Option<(InstanceId, Option<u16>)>,
}

/// Endpoint bound ahead of hub's answer with the relays we expect it to
/// return (override or the last answer), so bind + home relay (~1 s)
/// overlaps identity / hub work.
struct Prebound {
    relays: Vec<RelayUrl>,
    ep: AppResult<Endpoint>,
}

/// Guest side of a finished `Hello` / `Welcome` exchange.
struct Handshake {
    conn: Connection,
    send: SendStream,
    reader: BufReader<RecvStream>,
    host_name: String,
    welcome: (Vec<String>, Vec<String>),
    /// Control messages that arrived before `Welcome`, in order.
    early: Vec<ControlMsg>,
}

pub(crate) struct Session {
    pub(crate) role: RoomRole,
    pub(crate) room_id: RoomId,
    code: String,
    auth_mode: RoomAuthMode,
    kind: RoomKind,
    sig: Option<InstanceSig>,
    expires_at: String,
    password_protected: bool,
    pub(crate) local_addr: Option<SocketAddr>,
    /// Guest: `servers.dat` holding our entry for `local_addr` (set by `join`
    /// or `attach_instance`).
    servers_dat: StdMutex<Option<PathBuf>>,
    my_id: String,
    my_name: String,
    endpoint: Endpoint,
    cancel: CancellationToken,
    peers: StdMutex<Peers>,
    dgram_tx: mpsc::Sender<(String, Vec<u8>)>,
    dgram_rx: tokio::sync::Mutex<mpsc::Receiver<(String, Vec<u8>)>>,
    /// Our last published (speaking, muted).
    voice: StdMutex<(bool, bool)>,
    host: Option<HostCtx>,
}

fn lock<T>(m: &StdMutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Session {
    fn peers(&self) -> MutexGuard<'_, Peers> {
        lock(&self.peers)
    }

    fn state(&self) -> RoomState {
        let peers = self.peers();
        let mut list: Vec<Peer> = peers
            .order
            .iter()
            .filter(|id| **id != self.my_id)
            .filter_map(|id| peers.map.get(id).map(|e| e.peer.clone()))
            .collect();
        // Entries not (yet) in the order list.
        for (id, e) in &peers.map {
            if !peers.order.contains(id) {
                list.push(e.peer.clone());
            }
        }
        RoomState {
            room_id: self.room_id,
            code: self.code.clone(),
            role: self.role,
            auth_mode: self.auth_mode,
            kind: self.kind,
            sig: self.sig.clone(),
            peers: list,
            expires_at: self.expires_at.clone(),
            link: join_link(&self.code),
            password_protected: self.password_protected,
            local_addr: self.local_addr.map(|a| a.to_string()),
            world_open: self.world_port().map(|p| p.is_some()),
        }
    }

    /// Host of a game room: `Some(current LAN port)`.
    fn world_port(&self) -> Option<Option<u16>> {
        self.host
            .as_ref()
            .and_then(|h| h.world.as_ref())
            .map(|w| *w.borrow())
    }

    /// Queues `line` for the given peers (all when `only` is `None`), skipping
    /// `except`. Snapshots coalesce separately from the reliable FIFO; peers
    /// whose reliable message budget is exhausted are disconnected.
    fn send_lines(&self, line: &str, only: Option<&str>, except: Option<&str>) {
        let mut slow = Vec::new();
        for (id, e) in &self.peers().map {
            if Some(id.as_str()) == except || only.is_some_and(|o| o != id) {
                continue;
            }
            if let Some(tx) = &e.tx {
                if tx.try_send(line.to_owned()).is_err() {
                    if let Some(c) = &e.conn {
                        slow.push(c.clone());
                    }
                }
            }
        }
        for c in slow {
            c.close(3u32.into(), reasons::SLOW.as_bytes());
        }
    }

    fn send_to(&self, peer_id: &str, line: &str) {
        self.send_lines(line, Some(peer_id), None);
    }

    fn broadcast(&self, line: &str, except: Option<&str>) {
        self.send_lines(line, None, except);
    }

    fn connections(&self, except: Option<&str>) -> Vec<Connection> {
        self.peers()
            .map
            .iter()
            .filter(|(id, _)| Some(id.as_str()) != except)
            .filter_map(|(_, e)| e.conn.clone())
            .collect()
    }

    /// Voice speaker index of `id` (its position in `Welcome` order).
    fn speaker_index(&self, id: &str) -> Option<u8> {
        let p = self.peers();
        let i = p.order.iter().position(|x| x == id)?;
        u8::try_from(i).ok()
    }

    /// Peer currently holding speaker slot `index`; `None` for vacated or
    /// not yet announced slots.
    fn speaker_id(&self, index: u8) -> Option<String> {
        self.peers()
            .order
            .get(usize::from(index))
            .filter(|id| !id.is_empty())
            .cloned()
    }
}

/// Number of distinct speaker indexes (`VoiceHeader::speaker` is a `u8`).
const SPEAKER_SLOTS: usize = 256;

impl Peers {
    /// Host: gives `id` a speaker slot. Slots are never reused within a room
    /// while fresh ones remain, so in-flight frames of a peer that just left
    /// can't be credited to a newcomer.
    fn assign_slot(&mut self, id: &str) {
        if self.order.iter().any(|x| x == id) {
            return;
        }
        if self.order.len() < SPEAKER_SLOTS {
            self.order.push(id.to_owned());
        } else if let Some(slot) = self.order.iter_mut().skip(1).find(|x| x.is_empty()) {
            // 256 joins in one room: fall back to the oldest vacated slot.
            *slot = id.to_owned();
        } else {
            self.order.push(id.to_owned());
        }
    }

    /// Host: frees `id`'s slot, keeping every other index unchanged (an empty
    /// id in `Welcome` marks a vacated slot).
    fn vacate_slot(&mut self, id: &str) {
        if let Some(slot) = self.order.iter_mut().find(|x| *x == id) {
            slot.clear();
        }
    }
}

pub(crate) struct Inner {
    cfg: P2pConfig,
    downloader: Arc<dyn Downloader>,
    settings: Arc<dyn SettingsStore>,
    env: Arc<dyn RoomEnv>,
    observer: Arc<dyn RoomObserver>,
    /// Serialises create / join / leave.
    op: tokio::sync::Mutex<()>,
    session: StdMutex<Option<Arc<Session>>>,
    /// Last LAN port seen in a game log or a local LAN announcement; followed
    /// by a hosted game room for its lifetime.
    lan_port: Arc<watch::Sender<Option<LanSeen>>>,
    /// Relay URLs of hub's last answer (prebinding).
    relay_cache: StdMutex<Option<Vec<RelayUrl>>>,
    /// Endpoint key for the app's lifetime, so a host's ban of this launcher
    /// survives a rejoin.
    secret: SecretKey,
    /// Held while a state snapshot is taken and handed to the observer, so
    /// concurrent emitters can't deliver an older snapshot last.
    emit: StdMutex<()>,
}

impl Inner {
    pub(crate) fn current(&self) -> Option<Arc<Session>> {
        lock(&self.session).clone()
    }

    fn set_current(&self, s: Option<Arc<Session>>) {
        *lock(&self.session) = s;
    }

    /// Takes the session out if it is still `s`.
    fn take_if(&self, s: &Arc<Session>) -> bool {
        let mut guard = lock(&self.session);
        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, s)) {
            *guard = None;
            true
        } else {
            false
        }
    }
}

/// Rooms over iroh. Cheap to clone.
#[derive(Clone)]
pub struct P2pRooms {
    inner: Arc<Inner>,
}

impl P2pRooms {
    pub fn new(
        cfg: P2pConfig,
        downloader: Arc<dyn Downloader>,
        settings: Arc<dyn SettingsStore>,
        env: Arc<dyn RoomEnv>,
        observer: Arc<dyn RoomObserver>,
    ) -> Self {
        let (lan_port, _) = watch::channel(None);
        Self {
            inner: Arc::new(Inner {
                cfg,
                downloader,
                settings,
                env,
                observer,
                op: tokio::sync::Mutex::new(()),
                session: StdMutex::new(None),
                lan_port: Arc::new(lan_port),
                relay_cache: StdMutex::new(None),
                secret: SecretKey::generate(),
                emit: StdMutex::new(()),
            }),
        }
    }

    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }

    /// Feed log lines of a running game; picks up the integrated server's
    /// LAN port (server-thread lines only, chat is ignored). Used by a game
    /// room hosted for the same instance (now or later).
    pub fn feed_game_log(&self, instance: InstanceId, line: &str) {
        if let Some(port) = lan::port_from_log_line(line) {
            self.inner.lan_port.send_replace(Some(LanSeen {
                instance: Some(instance),
                port,
            }));
        }
    }

    /// Sets the host's LAN port explicitly (tests, manual override).
    pub fn set_lan_port(&self, port: Option<u16>) {
        self.inner.lan_port.send_replace(port.map(|port| LanSeen {
            instance: None,
            port,
        }));
    }

    /// Address of the local iroh endpoint while in a room (diagnostics, tests).
    pub fn endpoint_addr(&self) -> Option<EndpointAddr> {
        self.inner.current().map(|s| s.endpoint.addr())
    }

    async fn hub(&self) -> AppResult<HubClient> {
        let settings = self.inner.settings.get().await?;
        HubClient::new(
            self.inner.downloader.client(Route::Direct),
            match settings.hub_url.trim() {
                "" => lc_types::settings::DEFAULT_HUB_URL,
                url => url,
            },
        )
    }

    fn emit_state(&self) {
        let _emit = lock(&self.inner.emit);
        self.inner
            .observer
            .on_state(self.inner.current().map(|s| s.state()));
    }

    async fn bind_endpoint(
        &self,
        secret: SecretKey,
        relays: &[RelayUrl],
        accept: bool,
    ) -> AppResult<Endpoint> {
        let mode = if relays.is_empty() {
            RelayMode::Disabled
        } else {
            RelayMode::custom(relays.iter().cloned())
        };
        let mut b = Endpoint::builder(presets::Minimal)
            .secret_key(secret)
            .relay_mode(mode);
        if accept {
            b = b.alpns(vec![ALPN.to_vec()]);
        }
        if let Some(tweak) = &self.inner.cfg.endpoint_tweak {
            b = tweak(b);
        }
        let limit = self.inner.cfg.online_timeout;
        let t = Instant::now();
        let ep = tokio::time::timeout(limit, b.bind())
            .await
            .map_err(|_| timeout_err("endpoint bind").detail("step", "bind"))?
            .map_err(|e| net_err("cannot start p2p endpoint", e).detail("step", "bind"))?;
        if relays.is_empty() {
            return Ok(ep);
        }
        // Peers outside this LAN find us only through the home relay: without
        // it the room would look fine but nobody could join.
        let left = limit.saturating_sub(t.elapsed());
        if tokio::time::timeout(left, ep.online()).await.is_err() {
            ep.close().await;
            return Err(
                AppError::new(ErrorCode::Network, "cannot reach the p2p relay server")
                    .detail("reason", "relayUnreachable")
                    .detail("step", "online")
                    .detail(
                        "relays",
                        relays
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(","),
                    ),
            );
        }
        tracing::info!("rooms: endpoint online in {} ms", t.elapsed().as_millis());
        Ok(ep)
    }

    /// `RoomEnv::identity` with a time limit.
    async fn identity(&self) -> AppResult<Identity> {
        let t = Instant::now();
        let me = tokio::time::timeout(self.inner.cfg.identity_timeout, self.inner.env.identity())
            .await
            .map_err(|_| {
                AppError::new(ErrorCode::Network, "account check timed out")
                    .detail("reason", "timeout")
                    .detail("step", "identity")
                    .detail("source", "accounts")
            })??;
        tracing::info!(
            "rooms: identity resolved in {} ms (yggdrasil: {})",
            t.elapsed().as_millis(),
            me.hub_token.is_some()
        );
        Ok(me)
    }

    fn relays(&self, from_hub: Vec<String>) -> Vec<RelayUrl> {
        self.inner
            .cfg
            .relay_override
            .clone()
            .unwrap_or(from_hub)
            .iter()
            .filter_map(|u| u.parse::<RelayUrl>().ok())
            .collect()
    }

    /// Verified LAN port of `instance` (or of an unknown local game, from a
    /// LAN announcement), if one is known right now. A stale port (closed
    /// since) is forgotten.
    async fn probe_lan(&self, instance: InstanceId) -> Option<u16> {
        let seen =
            (*self.inner.lan_port.borrow()).filter(|s| s.instance.is_none_or(|i| i == instance))?;
        if lan::is_local_port_open(seen.port).await {
            return Some(seen.port);
        }
        self.forget_lan(seen);
        None
    }

    /// Drops `seen` if it is still the last LAN port.
    fn forget_lan(&self, seen: LanSeen) {
        self.inner.lan_port.send_if_modified(|v| {
            let same = *v == Some(seen);
            if same {
                *v = None;
            }
            same
        });
    }

    /// Host of a game room: follows the LAN world for the room's lifetime.
    /// A new port is taken only while the current one is closed (world not
    /// open yet, or reopened); a port that stops answering marks the world
    /// closed.
    async fn watch_world(self, s: Arc<Session>, instance: InstanceId) {
        let Some(world) = s.host.as_ref().and_then(|h| h.world.as_ref()) else {
            return;
        };
        if self.inner.cfg.lan_multicast {
            tokio::spawn(lan::listen_announcements(
                self.inner.lan_port.clone(),
                s.cancel.child_token(),
            ));
        }
        let mut rx = self.inner.lan_port.subscribe();
        rx.borrow_and_update();
        let mut misses = 0u8;
        loop {
            let tick = tokio::select! {
                () = s.cancel.cancelled() => return,
                r = rx.changed() => {
                    if r.is_err() {
                        return;
                    }
                    rx.borrow_and_update();
                    false
                }
                () = tokio::time::sleep(WORLD_POLL) => true,
            };
            let cur = *world.borrow();
            if let Some(port) = cur {
                if lan::is_local_port_open(port).await {
                    misses = 0;
                    // The world is up: another port can't take over.
                    let other = (*self.inner.lan_port.borrow()).filter(|v| v.port != port);
                    if let (false, Some(seen)) = (tick, other) {
                        tracing::debug!(
                            "rooms: ignoring LAN port {} while {port} is open",
                            seen.port
                        );
                        self.forget_lan(seen);
                    }
                    continue;
                }
            }
            let next = match self.probe_lan(instance).await {
                Some(p) if Some(p) != cur => Some(p),
                Some(_) => {
                    misses = 0;
                    continue;
                }
                None if cur.is_some() => {
                    misses += 1;
                    if misses < WORLD_MISSES {
                        continue;
                    }
                    None
                }
                None => continue,
            };
            misses = 0;
            world.send_replace(next);
            match next {
                Some(p) => tracing::info!("rooms: hosting LAN world on port {p}"),
                None => tracing::info!("rooms: LAN world closed"),
            }
            self.emit_state();
        }
    }

    /// Relays hub is expected to return: the override or its last answer.
    fn expected_relays(&self) -> Option<Vec<RelayUrl>> {
        match &self.inner.cfg.relay_override {
            Some(list) => Some(list.iter().filter_map(|u| u.parse().ok()).collect()),
            None => lock(&self.inner.relay_cache).clone(),
        }
    }

    async fn prebind(&self, accept: bool) -> Option<Prebound> {
        let relays = self.expected_relays()?;
        let ep = self
            .bind_endpoint(self.inner.secret.clone(), &relays, accept)
            .await;
        Some(Prebound { relays, ep })
    }

    /// Runs `prep` (identity, hub) while the endpoint is prebound. If `prep`
    /// fails, the bind is abandoned.
    async fn with_prebind<T>(
        &self,
        accept: bool,
        prep: impl std::future::Future<Output = AppResult<T>>,
    ) -> AppResult<(T, Option<Prebound>)> {
        let bind = self.prebind(accept);
        tokio::pin!(bind);
        tokio::pin!(prep);
        let mut bound = None;
        let value = tokio::select! {
            v = &mut prep => v,
            p = &mut bind => {
                bound = Some(p);
                (&mut prep).await
            }
        };
        match value {
            Ok(v) => {
                let pre = match bound {
                    Some(p) => p,
                    None => bind.await,
                };
                Ok((v, pre))
            }
            Err(e) => {
                discard(bound.flatten()).await;
                Err(e)
            }
        }
    }

    /// Endpoint for the relays hub returned: the prebound one when it used
    /// the same relays, otherwise a fresh bind.
    async fn endpoint_for(
        &self,
        pre: Option<Prebound>,
        from_hub: Vec<String>,
        accept: bool,
    ) -> (Vec<RelayUrl>, AppResult<Endpoint>) {
        let relays = self.relays(from_hub);
        if self.inner.cfg.relay_override.is_none() {
            *lock(&self.inner.relay_cache) = Some(relays.clone());
        }
        match pre {
            Some(p) if same_relays(&p.relays, &relays) => {
                tracing::debug!("rooms: using the prebound endpoint");
                return (relays, p.ep);
            }
            other => discard(other).await,
        }
        let ep = self
            .bind_endpoint(self.inner.secret.clone(), &relays, accept)
            .await;
        (relays, ep)
    }

    // ---------------------------------------------------------------- host

    /// Creates the room right away; the LAN world may be opened later
    /// (`RoomState::world_open`).
    async fn create_room(
        &self,
        instance: InstanceId,
        auth_mode: RoomAuthMode,
        password: Option<String>,
    ) -> AppResult<RoomState> {
        let _op = self.inner.op.lock().await;
        self.create_room_locked(instance, auth_mode, password).await
    }

    /// Caller holds `op` through both the active-room check and publication.
    async fn create_room_locked(
        &self,
        instance: InstanceId,
        auth_mode: RoomAuthMode,
        password: Option<String>,
    ) -> AppResult<RoomState> {
        if self.inner.current().is_some() {
            return Err(AppError::new(ErrorCode::Conflict, "already in a room"));
        }
        let password = password.filter(|p| !p.is_empty()).map(Secret::new);
        let prep = async {
            let hub = self.hub().await?;
            let me = self.identity().await?;
            check_host_auth_mode(auth_mode, &me)?;
            let sig = self.inner.env.instance_sig(instance).await?;
            let port = self.probe_lan(instance).await;
            Ok((hub, me, sig, port))
        };
        let ((hub, me, sig, port), pre) = self.with_prebind(true, prep).await?;
        match port {
            Some(p) => tracing::info!("rooms: hosting LAN world on port {p}"),
            None => tracing::info!("rooms: room created before the world is open to LAN"),
        }
        let mut pre = pre;
        let res = self
            .start_hosting(
                Hosting {
                    hub,
                    me,
                    kind: RoomKind::Game,
                    sig: Some(sig),
                    auth_mode,
                    password,
                    game: Some((instance, port)),
                },
                &mut pre,
            )
            .await;
        discard(pre).await;
        res
    }

    async fn create_voice_room(&self, password: Option<String>) -> AppResult<RoomState> {
        let _op = self.inner.op.lock().await;
        if self.inner.current().is_some() {
            return Err(AppError::new(ErrorCode::Conflict, "already in a room"));
        }
        let password = password.filter(|p| !p.is_empty()).map(Secret::new);
        let prep = async {
            let hub = self.hub().await?;
            let me = self.identity().await?;
            Ok((hub, me))
        };
        let ((hub, mut me), mut pre) = self.with_prebind(true, prep).await?;
        // Never waits for a LAN world: voice rooms have no game tunnel.
        let res = loop {
            // No game server here: the mode only says whether guests must prove
            // a Yggdrasil account (and lets bans stick to the profile).
            let auth_mode = if me.hub_token.is_some() {
                RoomAuthMode::Yggdrasil
            } else {
                RoomAuthMode::Open
            };
            let res = self
                .start_hosting(
                    Hosting {
                        hub: hub.clone(),
                        me: me.clone(),
                        kind: RoomKind::Voice,
                        sig: None,
                        auth_mode,
                        password: password.clone(),
                        game: None,
                    },
                    &mut pre,
                )
                .await;
            match res {
                // Hub refused our Yggdrasil token: a voice room works without
                // it, guests just aren't required to have an account.
                Err(e)
                    if me.hub_token.is_some()
                        && matches!(e.code, ErrorCode::AuthExpired | ErrorCode::AuthRequired) =>
                {
                    tracing::warn!(
                        "rooms: hub rejected the account token ({:?}), hosting an open voice room",
                        e.code
                    );
                    me.hub_token = None;
                }
                other => break other,
            }
        };
        discard(pre).await;
        res
    }

    /// Registers the room in hub and starts accepting peers. Caller holds `op`.
    /// Takes the prebound endpoint once hub accepted the room.
    async fn start_hosting(&self, h: Hosting, pre: &mut Option<Prebound>) -> AppResult<RoomState> {
        let Hosting {
            hub,
            me,
            kind,
            sig,
            auth_mode,
            password,
            game,
        } = h;
        let my_id = self.inner.secret.public().to_string();
        let req = CreateRoomReq {
            endpoint_id: my_id.clone(),
            kind,
            sig: sig.clone(),
            auth_mode,
            max_peers: self.inner.cfg.max_peers,
            password_protected: password.is_some(),
        };
        let t = Instant::now();
        let resp = hub.create_room(&req, me.hub_token.as_ref()).await?;
        tracing::info!(
            "rooms: hub created the room in {} ms",
            t.elapsed().as_millis()
        );
        let host_token = Secret::new(resp.host_token);
        let (_, bound) = self.endpoint_for(pre.take(), resp.relay_urls, true).await;
        let endpoint = match bound {
            Ok(ep) => ep,
            Err(e) => {
                let _ = hub.close_room(resp.room_id, &host_token).await;
                return Err(e);
            }
        };

        let (dgram_tx, dgram_rx) = mpsc::channel(DGRAM_QUEUE);
        let session = Arc::new(Session {
            role: RoomRole::Host,
            room_id: resp.room_id,
            code: resp.code,
            auth_mode,
            kind,
            sig,
            expires_at: resp.expires_at,
            password_protected: password.is_some(),
            local_addr: None,
            servers_dat: StdMutex::new(None),
            my_id: my_id.clone(),
            my_name: clean_name(&me.name),
            endpoint,
            cancel: CancellationToken::new(),
            peers: StdMutex::new(Peers {
                order: vec![my_id],
                map: BTreeMap::new(),
            }),
            dgram_tx,
            dgram_rx: tokio::sync::Mutex::new(dgram_rx),
            voice: StdMutex::new((false, false)),
            host: Some(HostCtx {
                hub,
                host_token,
                password,
                world: game.map(|(_, port)| watch::channel(port).0),
                banned: StdMutex::new(HashSet::new()),
                pw_fails: StdMutex::new(HashMap::new()),
                instance: game.map(|(i, _)| i),
                pack: tokio::sync::Mutex::new(None),
            }),
        });
        self.inner.set_current(Some(session.clone()));
        let state = {
            let _emit = lock(&self.inner.emit);
            let state = session.state();
            self.inner.observer.on_state(Some(state.clone()));
            state
        };
        if let Some((instance, _)) = game {
            tokio::spawn(self.clone().watch_world(session.clone(), instance));
        }
        tokio::spawn(self.clone().host_accept_loop(session.clone()));
        Ok(state)
    }

    async fn host_accept_loop(self, s: Arc<Session>) {
        loop {
            let incoming = tokio::select! {
                () = s.cancel.cancelled() => return,
                i = s.endpoint.accept() => match i {
                    Some(i) => i,
                    None => return,
                },
            };
            let this = self.clone();
            let s2 = s.clone();
            tokio::spawn(async move {
                if let Err(e) = this.host_handle(s2, incoming).await {
                    tracing::debug!("rooms: peer handshake failed: {}", e.message);
                }
            });
        }
    }

    async fn host_handle(&self, s: Arc<Session>, incoming: Incoming) -> AppResult<()> {
        let Some(host) = s.host.as_ref() else {
            return Ok(());
        };
        let hello_timeout = self.inner.cfg.hello_timeout;
        let conn = incoming
            .accept()
            .map_err(|e| net_err("incoming", e))?
            .await
            .map_err(|e| net_err("incoming", e))?;
        let remote = conn.remote_id().to_string();
        let (mut send, recv) = tokio::time::timeout(hello_timeout, conn.accept_bi())
            .await
            .map_err(|_| timeout_err("hello"))?
            .map_err(|e| net_err("control stream", e))?;
        let mut reader = BufReader::new(recv);
        let line = tokio::time::timeout(hello_timeout, wire::read_line(&mut reader, MAX_LINE))
            .await
            .map_err(|_| timeout_err("hello"))??
            .ok_or_else(|| wire::proto_err("no hello"))?;
        let ControlMsg::Hello {
            protocol,
            name,
            uuid,
            peer_token,
            password_proof,
        } = wire::decode(&line)?
        else {
            return reject(&conn, &mut send, reasons::PROTOCOL).await;
        };
        if protocol != PROTOCOL_VERSION {
            return reject(&conn, &mut send, reasons::PROTOCOL).await;
        }
        let Some(token_uuid) = wire::verify_peer_token(
            &peer_token,
            host.host_token.expose(),
            s.room_id,
            &remote,
            unix_now(),
        ) else {
            return reject(&conn, &mut send, reasons::BAD_TOKEN).await;
        };
        // Ban identity: the hub-verified uuid from the token (never Hello's),
        // only in yggdrasil rooms where it means something.
        let uuid_key = token_uuid
            .as_deref()
            .filter(|_| s.auth_mode == RoomAuthMode::Yggdrasil)
            .map(normalize_uuid);
        let uuid = match (&uuid_key, token_uuid) {
            (Some(_), Some(verified)) => Some(verified),
            _ => uuid,
        };
        let banned = {
            let b = lock(&host.banned);
            b.contains(&remote) || uuid_key.as_ref().is_some_and(|u| b.contains(u))
        };
        if banned {
            return reject(&conn, &mut send, reasons::BANNED).await;
        }
        let max_guests = usize::try_from(self.inner.cfg.max_peers.saturating_sub(1)).unwrap_or(0);
        let full = {
            let p = s.peers();
            !p.map.contains_key(&remote) && p.map.len() >= max_guests
        };
        if full {
            return reject(&conn, &mut send, reasons::ROOM_FULL).await;
        }
        if let Some(password) = host.password.as_ref() {
            if password_locked(host, &remote) {
                return reject(&conn, &mut send, reasons::RATE_LIMITED).await;
            }
            let ekm = ekm(&conn, s.room_id)?;
            let ok = password_proof
                .as_deref()
                .is_some_and(|p| wire::verify_password_proof(password.expose(), &ekm, p));
            if !ok {
                note_password_failure(host, &remote);
                return reject(&conn, &mut send, reasons::BAD_PASSWORD).await;
            }
            lock(&host.pw_fails).remove(&remote);
        }

        // Accepted: introduce ourselves, then everyone gets a fresh Welcome.
        let host_hello = wire::encode(&ControlMsg::Hello {
            protocol: PROTOCOL_VERSION,
            name: s.my_name.clone(),
            uuid: None,
            peer_token: String::new(),
            password_proof: None,
        })?;
        send.write_all(host_hello.as_bytes())
            .await
            .map_err(|e| net_err("control stream", e))?;
        let (tx, rx) = control::channel();
        spawn_writer(conn.clone(), send, rx);
        let peer = Peer {
            peer_id: remote.clone(),
            name: clean_name(&name),
            uuid,
            path: PathKind::Connecting,
            rtt_ms: None,
            speaking: false,
            muted: false,
        };
        let replaced = {
            let mut p = s.peers();
            let old = p.map.insert(
                remote.clone(),
                PeerEntry {
                    peer: peer.clone(),
                    conn: Some(conn.clone()),
                    tx: Some(tx),
                    ban_uuid: uuid_key,
                },
            );
            p.assign_slot(&remote);
            old
        };
        if let Some(old) = replaced.and_then(|e| e.conn) {
            old.close(0u32.into(), b"replaced");
        }
        self.host_broadcast_welcome(&s)?;
        // Current voice states: ours, then the other guests' (relayed).
        let mut states = vec![(None, *lock(&s.voice))];
        states.extend(
            s.peers()
                .map
                .iter()
                .filter(|(id, _)| **id != remote)
                .map(|(id, e)| (Some(id.clone()), (e.peer.speaking, e.peer.muted))),
        );
        for (peer, (speaking, muted)) in states {
            if speaking || muted {
                let line = wire::encode(&ControlMsg::VoiceState {
                    speaking,
                    muted,
                    peer,
                })?;
                s.send_to(&remote, &line);
            }
        }
        self.inner.observer.on_peer(peer, true);
        self.emit_state();

        tokio::spawn(
            self.clone()
                .monitor_path(s.clone(), remote.clone(), conn.clone()),
        );
        tokio::spawn(
            self.clone()
                .datagram_loop(s.clone(), remote.clone(), conn.clone()),
        );
        tokio::spawn(self.clone().host_streams(s.clone(), conn.clone()));
        let control = self.clone().control_loop(s.clone(), remote.clone(), reader);
        tokio::select! {
            () = s.cancel.cancelled() => {}
            () = control => { conn.close(0u32.into(), b"bye"); }
            _ = conn.closed() => {}
        }
        self.host_remove_peer(&s, &remote, &conn)?;
        Ok(())
    }

    fn host_broadcast_welcome(&self, s: &Session) -> AppResult<()> {
        let (peers, peer_names) = {
            let p = s.peers();
            let names = p
                .order
                .iter()
                .map(|id| {
                    if *id == s.my_id {
                        s.my_name.clone()
                    } else {
                        p.map
                            .get(id)
                            .map(|e| e.peer.name.clone())
                            .unwrap_or_default()
                    }
                })
                .collect();
            (p.order.clone(), names)
        };
        let line = wire::encode(&ControlMsg::Welcome { peers, peer_names })?;
        s.broadcast(&line, None);
        Ok(())
    }

    fn host_remove_peer(&self, s: &Arc<Session>, id: &str, conn: &Connection) -> AppResult<()> {
        if s.cancel.is_cancelled() {
            return Ok(());
        }
        let removed = {
            let mut p = s.peers();
            let same = p
                .map
                .get(id)
                .and_then(|e| e.conn.as_ref())
                .is_some_and(|c| c.stable_id() == conn.stable_id());
            if same {
                p.vacate_slot(id);
                p.map.remove(id)
            } else {
                None
            }
        };
        if let Some(e) = removed {
            self.host_broadcast_welcome(s)?;
            self.inner.observer.on_peer(e.peer, false);
            self.emit_state();
        }
        Ok(())
    }

    async fn kick_peer(&self, peer_id: &str) -> AppResult<()> {
        let s = self.require_session()?;
        let Some(host) = s.host.as_ref().filter(|_| s.role == RoomRole::Host) else {
            return Err(AppError::new(
                ErrorCode::PermissionDenied,
                "only the host can kick",
            ));
        };
        let line = wire::encode(&ControlMsg::Kick {
            reason: reasons::KICKED.into(),
        })?;
        let entry = {
            let mut p = s.peers();
            let e = p.map.remove(peer_id);
            if e.is_some() {
                p.vacate_slot(peer_id);
            }
            e
        };
        let Some(entry) = entry else {
            return Err(
                AppError::new(ErrorCode::NotFound, "no such peer").detail("peerId", peer_id)
            );
        };
        // Banned for the room's lifetime: endpoint id, plus the profile uuid
        // in yggdrasil rooms (a new endpoint id is free to generate).
        {
            let mut b = lock(&host.banned);
            b.insert(peer_id.to_owned());
            if let Some(u) = &entry.ban_uuid {
                b.insert(u.clone());
            }
        }
        if let Some(tx) = &entry.tx {
            let _ = tx.try_send(line);
        }
        if let Some(conn) = entry.conn.clone() {
            tokio::spawn(async move {
                // Give the Kick line a moment to arrive before closing.
                let _ = tokio::time::timeout(Duration::from_millis(500), conn.closed()).await;
                conn.close(2u32.into(), reasons::KICKED.as_bytes());
            });
        }
        self.host_broadcast_welcome(&s)?;
        self.inner.observer.on_peer(entry.peer, false);
        self.emit_state();
        Ok(())
    }

    // --------------------------------------------------------------- guest

    async fn join_room(
        &self,
        code: &str,
        instance: Option<InstanceId>,
        password: Option<String>,
    ) -> AppResult<RoomState> {
        let code = parse_code(code)?;
        let _op = self.inner.op.lock().await;
        if self.inner.current().is_some() {
            return Err(AppError::new(ErrorCode::Conflict, "already in a room"));
        }
        let password = password.filter(|p| !p.is_empty()).map(Secret::new);
        let prep = async {
            let hub = self.hub().await?;
            let me = self.identity().await?;
            // Computed up front so a broken instance fails before hub is asked.
            let local_sig = match instance {
                Some(i) => Some(self.inner.env.instance_sig(i).await?),
                None => None,
            };
            let my_id = self.inner.secret.public().to_string();
            let resp = hub
                .join_room(
                    &code,
                    &my_id,
                    &clean_name(&me.name),
                    me.uuid.as_deref(),
                    me.hub_token.as_ref(),
                )
                .await
                .map_err(|e| {
                    if e.code == ErrorCode::AuthRequired && me.hub_token.is_none() {
                        e.detail("reason", "yggdrasilAccountRequired")
                    } else {
                        e
                    }
                })?;
            if resp.auth_mode == RoomAuthMode::Yggdrasil && me.hub_token.is_none() {
                return Err(AppError::new(
                    ErrorCode::AuthRequired,
                    "this room needs an account on the project's Yggdrasil server",
                )
                .detail("reason", "yggdrasilAccountRequired"));
            }
            if resp.kind == RoomKind::Game {
                let remote = resp.sig.as_ref().ok_or_else(|| {
                    AppError::new(
                        ErrorCode::Network,
                        "unexpected hub response: game room without sig",
                    )
                })?;
                // No instance yet: the guest fetches the host's pack and
                // calls `attach_instance` later.
                if let Some(local) = local_sig.as_ref() {
                    check_sig(remote, local)?;
                }
            }
            if resp.password_protected && password.is_none() {
                return Err(
                    AppError::new(ErrorCode::InvalidInput, "room password required")
                        .detail("reason", "passwordRequired"),
                );
            }
            let host_id: EndpointId = resp
                .host_endpoint_id
                .parse()
                .map_err(|e| net_err("invalid host endpoint id", e))?;
            Ok((me, resp, host_id))
        };
        let ((me, resp, host_id), pre) = self.with_prebind(false, prep).await?;
        let my_id = self.inner.secret.public().to_string();
        let (relays, bound) = self.endpoint_for(pre, resp.relay_urls.clone(), false).await;
        let endpoint = bound?;

        let handshake = self
            .guest_connect(
                &endpoint,
                host_id,
                &relays,
                resp.room_id,
                &me,
                &resp.peer_token,
                password.as_ref(),
            )
            .await;
        let Handshake {
            conn,
            send,
            reader,
            host_name,
            welcome,
            early,
        } = match handshake {
            Ok(v) => v,
            Err(e) => {
                endpoint.close().await;
                return Err(e);
            }
        };

        // Game rooms: local TCP port tunnelled to the host's world.
        let listener = if resp.kind == RoomKind::Game {
            let bound = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
                Ok(l) => l.local_addr().map(|a| (l, a)),
                Err(e) => Err(e),
            };
            match bound {
                Ok(v) => Some(v),
                Err(e) => {
                    conn.close(0u32.into(), b"bye");
                    endpoint.close().await;
                    return Err(e.into());
                }
            }
        } else {
            None
        };
        let local_addr = listener.as_ref().map(|(_, a)| *a);
        // Our entry in the instance's server list (multiplayer screen).
        let servers_dat = match (local_addr, instance) {
            (Some(addr), Some(i)) => match self.inner.env.game_dir(i) {
                Some(dir) => {
                    let path = servers::servers_dat(&dir);
                    add_server_entry(path.clone(), host_name.clone(), addr).await;
                    Some(path)
                }
                None => None,
            },
            _ => None,
        };

        let host_key = host_id.to_string();
        let (tx, rx) = control::channel();
        spawn_writer(conn.clone(), send, rx);
        let (dgram_tx, dgram_rx) = mpsc::channel(DGRAM_QUEUE);
        let mut peers = Peers::default();
        peers.map.insert(
            host_key.clone(),
            PeerEntry {
                peer: Peer {
                    peer_id: host_key.clone(),
                    name: host_name.clone(),
                    uuid: None,
                    path: PathKind::Connecting,
                    rtt_ms: None,
                    speaking: false,
                    muted: false,
                },
                conn: Some(conn.clone()),
                tx: Some(tx),
                ban_uuid: None,
            },
        );
        apply_welcome(&mut peers, welcome.0, welcome.1, &my_id, &host_key);
        let session = Arc::new(Session {
            role: RoomRole::Guest,
            room_id: resp.room_id,
            code,
            auth_mode: resp.auth_mode,
            kind: resp.kind,
            sig: resp.sig.filter(|_| resp.kind == RoomKind::Game),
            expires_at: String::new(),
            password_protected: resp.password_protected,
            local_addr,
            servers_dat: StdMutex::new(servers_dat),
            my_id,
            my_name: clean_name(&me.name),
            endpoint,
            cancel: CancellationToken::new(),
            peers: StdMutex::new(peers),
            dgram_tx,
            dgram_rx: tokio::sync::Mutex::new(dgram_rx),
            voice: StdMutex::new((false, false)),
            host: None,
        });
        self.inner.set_current(Some(session.clone()));
        // Initial snapshot goes out before any task can emit a newer one, so
        // the observer never ends on a stale state.
        let state = {
            let _emit = lock(&self.inner.emit);
            let state = session.state();
            self.inner.observer.on_state(Some(state.clone()));
            state
        };

        if let Some((listener, local_addr)) = listener {
            tokio::spawn(guest_tunnel(listener, conn.clone(), session.cancel.clone()));
            if self.inner.cfg.lan_multicast {
                tokio::spawn(lan::announce(
                    format!("{host_name} (MineDed)"),
                    local_addr.port(),
                    session.cancel.clone(),
                ));
            }
        }
        tokio::spawn(
            self.clone()
                .monitor_path(session.clone(), host_key.clone(), conn.clone()),
        );
        tokio::spawn(
            self.clone()
                .datagram_loop(session.clone(), host_key.clone(), conn.clone()),
        );
        tokio::spawn(
            self.clone()
                .guest_lifetime(session.clone(), host_key, conn, reader, early),
        );
        Ok(state)
    }

    /// Connects, sends `Hello` and waits for the host's `Hello` + `Welcome`.
    #[allow(clippy::too_many_arguments)]
    async fn guest_connect(
        &self,
        endpoint: &Endpoint,
        host_id: EndpointId,
        relays: &[RelayUrl],
        room_id: RoomId,
        me: &Identity,
        peer_token: &str,
        password: Option<&Secret>,
    ) -> AppResult<Handshake> {
        let mut addr = EndpointAddr::new(host_id);
        for r in relays {
            addr = addr.with_relay_url(r.clone());
        }
        let conn =
            tokio::time::timeout(self.inner.cfg.connect_timeout, endpoint.connect(addr, ALPN))
                .await
                .map_err(|_| {
                    AppError::new(ErrorCode::Network, "host is unreachable")
                        .detail("reason", "timeout")
                })?
                .map_err(|e| net_err("host is unreachable", e))?;
        let (mut send, recv) = conn
            .open_bi()
            .await
            .map_err(|e| net_err("control stream", e))?;
        let password_proof = match password {
            Some(p) => Some(wire::password_proof(p.expose(), &ekm(&conn, room_id)?)),
            None => None,
        };
        let hello = wire::encode(&ControlMsg::Hello {
            protocol: PROTOCOL_VERSION,
            name: clean_name(&me.name),
            uuid: me.uuid.clone(),
            peer_token: peer_token.to_owned(),
            password_proof,
        })?;
        send.write_all(hello.as_bytes())
            .await
            .map_err(|e| net_err("control stream", e))?;
        let mut reader = BufReader::new(recv);
        let mut host_name = String::from("Host");
        let mut early = Vec::new();
        let handshake = async {
            loop {
                let line = wire::read_line(&mut reader, MAX_LINE).await?;
                let Some(line) = line else {
                    return Err(AppError::new(
                        ErrorCode::Network,
                        "host closed the connection",
                    ));
                };
                match wire::decode(&line)? {
                    ControlMsg::Hello { name, .. } => host_name = clean_name(&name),
                    ControlMsg::Welcome { peers, peer_names } => return Ok((peers, peer_names)),
                    ControlMsg::Kick { reason } => return Err(kick_error(&reason)),
                    // Broadcasts that raced ahead of our Welcome (chat, voice
                    // states): replayed once the session exists.
                    msg if early.len() < CONTROL_QUEUE => early.push(msg),
                    _ => {}
                }
            }
        };
        let welcome = match tokio::time::timeout(self.inner.cfg.hello_timeout, handshake).await {
            Ok(Ok(w)) => w,
            Ok(Err(e)) => {
                conn.close(0u32.into(), b"bye");
                return Err(e);
            }
            Err(_) => {
                conn.close(0u32.into(), b"bye");
                return Err(timeout_err("welcome"));
            }
        };
        Ok(Handshake {
            conn,
            send,
            reader,
            host_name,
            welcome,
            early,
        })
    }

    async fn guest_lifetime(
        self,
        s: Arc<Session>,
        host_key: String,
        conn: Connection,
        reader: BufReader<RecvStream>,
        early: Vec<ControlMsg>,
    ) {
        let this = self.clone();
        let s2 = s.clone();
        let control = async move {
            for msg in early {
                if !this.on_control(&s2, &host_key, msg) {
                    return;
                }
            }
            this.control_loop(s2, host_key, reader).await;
        };
        tokio::select! {
            () = s.cancel.cancelled() => return,
            () = control => {}
            _ = conn.closed() => {}
        }
        // Host left, closed the room or kicked us.
        if self.inner.take_if(&s) {
            shutdown(&s).await;
            self.emit_state();
        }
    }

    // -------------------------------------------------------------- shared

    /// Reads control messages from one peer until EOF / error / Bye.
    async fn control_loop(self, s: Arc<Session>, from: String, mut reader: BufReader<RecvStream>) {
        loop {
            let line = match wire::read_line(&mut reader, MAX_LINE).await {
                Ok(Some(l)) => l,
                Ok(None) | Err(_) => return,
            };
            let Ok(msg) = wire::decode(&line) else {
                continue;
            };
            if !self.on_control(&s, &from, msg) {
                return;
            }
        }
    }

    /// Handles one control message from `from`; `false` ends the stream.
    fn on_control(&self, s: &Arc<Session>, from: &str, msg: ControlMsg) -> bool {
        match msg {
            ControlMsg::Ping { nonce } => {
                if let Ok(l) = wire::encode(&ControlMsg::Pong { nonce }) {
                    s.send_to(from, &l);
                }
            }
            ControlMsg::Chat {
                id,
                text,
                sent_at,
                from: orig,
                from_name,
            } => {
                self.on_chat(s, from, (orig, from_name), id, text, sent_at);
            }
            ControlMsg::VoiceState {
                speaking,
                muted,
                peer,
            } => {
                // The host trusts only the connection identity; guests
                // accept the host's attribution of relayed states.
                let target = match (s.role, peer) {
                    (RoomRole::Guest, Some(p)) => p,
                    _ => from.to_owned(),
                };
                if target == s.my_id {
                    return true;
                }
                let changed = match s.peers().map.get_mut(&target) {
                    Some(e) if (e.peer.speaking, e.peer.muted) != (speaking, muted) => {
                        e.peer.speaking = speaking;
                        e.peer.muted = muted;
                        true
                    }
                    _ => false,
                };
                if changed {
                    if s.role == RoomRole::Host {
                        let relay = wire::encode(&ControlMsg::VoiceState {
                            speaking,
                            muted,
                            peer: Some(from.to_owned()),
                        });
                        if let Ok(line) = relay {
                            s.broadcast(&line, Some(from));
                        }
                    }
                    self.emit_state();
                }
            }
            ControlMsg::Welcome { peers, peer_names } if s.role == RoomRole::Guest => {
                apply_welcome(&mut s.peers(), peers, peer_names, &s.my_id, from);
                self.emit_state();
            }
            ControlMsg::Hello { name, .. } if s.role == RoomRole::Guest => {
                if let Some(e) = s.peers().map.get_mut(from) {
                    e.peer.name = clean_name(&name);
                }
                self.emit_state();
            }
            ControlMsg::Kick { .. } | ControlMsg::Bye => return false,
            _ => {}
        }
        true
    }

    fn on_chat(
        &self,
        s: &Session,
        from: &str,
        (orig, orig_name): (Option<String>, Option<String>),
        id: String,
        text: String,
        sent_at: String,
    ) {
        let text: String = text.chars().take(MAX_CHAT_CHARS).collect();
        let conn_name = s
            .peers()
            .map
            .get(from)
            .map(|e| e.peer.name.clone())
            .unwrap_or_default();
        let (from_peer, from_name) = match (s.role, orig) {
            // Guests only talk to the host; it names the original sender.
            (RoomRole::Guest, Some(f)) if f != from => (f, orig_name.unwrap_or_default()),
            // The host trusts only the connection identity.
            _ => (from.to_owned(), conn_name),
        };
        if s.role == RoomRole::Host {
            let fwd = wire::encode(&ControlMsg::Chat {
                id: id.clone(),
                text: text.clone(),
                sent_at: sent_at.clone(),
                from: Some(from_peer.clone()),
                from_name: Some(from_name.clone()),
            });
            if let Ok(line) = fwd {
                s.broadcast(&line, Some(from));
            }
        }
        self.inner.observer.on_chat(ChatMessage {
            id,
            from_peer,
            from_name,
            text,
            sent_at,
            via_relay: false,
        });
    }

    async fn datagram_loop(self, s: Arc<Session>, from: String, conn: Connection) {
        loop {
            let data = tokio::select! {
                () = s.cancel.cancelled() => return,
                d = conn.read_datagram() => match d {
                    Ok(d) => d,
                    Err(_) => return,
                },
            };
            if data.len() > MAX_DATAGRAM {
                continue;
            }
            let mut data = data.to_vec();
            let mut sender = from.clone();
            if s.role == RoomRole::Host {
                // Authoritative speaker index: a guest cannot speak as someone else.
                if speaker(&data).is_some() {
                    match s.speaker_index(&from) {
                        Some(idx) => set_speaker(&mut data, idx),
                        // Left (or slotless): never forward a forgeable index.
                        None => continue,
                    }
                }
                for other in s.connections(Some(&from)) {
                    if other.max_datagram_size().is_some_and(|m| data.len() <= m) {
                        let _ = other.send_datagram(data.clone().into());
                    }
                }
            } else if let Some(idx) = speaker(&data) {
                // Forwarded by the host on behalf of another guest. A vacated
                // or not yet announced slot: the sender is unknown, drop it
                // rather than mis-credit it.
                let Some(id) = s.speaker_id(idx) else {
                    continue;
                };
                if id != s.my_id {
                    sender = id;
                }
            }
            // Voice is lossy anyway: drop when the consumer lags.
            let _ = s.dgram_tx.try_send((sender, data));
        }
    }

    async fn monitor_path(self, s: Arc<Session>, peer_id: String, conn: Connection) {
        loop {
            let (kind, rtt) = path_info(&conn);
            let changed = {
                let mut p = s.peers();
                let mut changed = false;
                let guest = s.role == RoomRole::Guest;
                for (id, e) in p.map.iter_mut() {
                    // Guests reach everyone through the host connection.
                    let mirrors = guest && e.conn.is_none();
                    if (*id == peer_id || mirrors) && significant(&e.peer, kind, rtt) {
                        e.peer.path = kind;
                        e.peer.rtt_ms = rtt;
                        changed = true;
                    }
                }
                changed
            };
            if changed {
                self.emit_state();
            }
            tokio::select! {
                () = s.cancel.cancelled() => return,
                _ = conn.closed() => return,
                () = tokio::time::sleep(PATH_POLL) => {}
            }
        }
    }

    // ----------------------------------------------------------- host pack

    /// Host: every bi-stream after the control stream starts with a
    /// `StreamOpen` line: a game connection to the world's current LAN port
    /// (refused while the world isn't open and in voice rooms) or a pack
    /// request. Only admitted peers get here.
    async fn host_streams(self, s: Arc<Session>, conn: Connection) {
        loop {
            let (send, recv) = tokio::select! {
                () = s.cancel.cancelled() => return,
                st = conn.accept_bi() => match st {
                    Ok(v) => v,
                    Err(_) => return,
                },
            };
            tokio::spawn(self.clone().host_stream(s.clone(), send, recv));
        }
    }

    async fn host_stream(self, s: Arc<Session>, mut send: SendStream, mut recv: RecvStream) {
        let open = tokio::time::timeout(
            self.inner.cfg.hello_timeout,
            wire::read_line_unbuffered(&mut recv, MAX_OPEN_LINE),
        )
        .await;
        let open = match open {
            Ok(Ok(line)) => serde_json::from_str::<StreamOpen>(&line).ok(),
            _ => None,
        };
        match open {
            Some(StreamOpen::Game) => match s.world_port().flatten() {
                Some(port) => serve_game_stream(send, recv, port).await,
                None => {
                    let _ = send.reset(1u32.into());
                    let _ = recv.stop(1u32.into());
                }
            },
            Some(StreamOpen::Pack { version }) => {
                let _ = recv.stop(0u32.into());
                tokio::select! {
                    () = s.cancel.cancelled() => {
                        let _ = send.reset(1u32.into());
                    }
                    r = self.serve_pack(&s, &mut send, version) => {
                        if let Err(e) = r {
                            tracing::debug!("rooms: pack transfer failed: {}", e.message);
                            let _ = send.reset(1u32.into());
                        }
                    }
                }
            }
            None => {
                let _ = send.reset(1u32.into());
            }
        }
    }

    /// Host: answers one pack request (`PackReply` line, then the file).
    async fn serve_pack(&self, s: &Session, send: &mut SendStream, version: u32) -> AppResult<()> {
        let (line, file) = match self.host_pack(s, version).await {
            Ok(p) => (
                wire::encode(&PackReply::Ready {
                    size: p.size,
                    sha256: p.sha256.clone(),
                })?,
                Some(p),
            ),
            Err(reason) => (
                wire::encode(&PackReply::Error {
                    reason: reason.to_owned(),
                })?,
                None,
            ),
        };
        send.write_all(line.as_bytes())
            .await
            .map_err(|e| net_err("pack stream", e))?;
        if let Some(p) = file {
            let mut f = tokio::fs::File::open(&p.path).await?.take(p.size);
            tokio::io::copy(&mut f, send)
                .await
                .map_err(|e| net_err("pack stream", e))?;
        }
        send.finish().map_err(|e| net_err("pack stream", e))?;
        Ok(())
    }

    /// Host: the room's exported pack (exported on first request, cached per
    /// room). `Err` is the wire reason for `PackReply::Error`.
    async fn host_pack(&self, s: &Session, version: u32) -> Result<PackFile, &'static str> {
        if version != PACK_VERSION {
            return Err("unsupported");
        }
        let Some((h, instance)) = s.host.as_ref().and_then(|h| h.instance.map(|i| (h, i))) else {
            return Err("not_game_room");
        };
        let mut cache = h.pack.lock().await;
        let pack = match cache.as_ref() {
            Some(p) => p.clone(),
            None => {
                let path = self.inner.env.export_pack(instance).await.map_err(|e| {
                    tracing::warn!("rooms: pack export failed: {}", e.message);
                    "export_failed"
                })?;
                let p = match file_sha256(&path).await {
                    Ok((size, sha256)) => PackFile { path, size, sha256 },
                    Err(e) => {
                        tracing::warn!("rooms: exported pack is unreadable: {}", e.message);
                        let _ = tokio::fs::remove_file(&path).await;
                        return Err("export_failed");
                    }
                };
                *cache = Some(p.clone());
                p
            }
        };
        if pack.size > MAX_PACK_BYTES {
            return Err("too_large");
        }
        Ok(pack)
    }

    /// Guest: fetches the host's pack into `RoomEnv::pack_dir`.
    async fn download_pack(&self, sink: &dyn ProgressSink) -> AppResult<String> {
        let s = self.require_session()?;
        if s.role != RoomRole::Guest || s.kind != RoomKind::Game {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "only guests of game rooms can download the host's pack",
            )
            .detail("reason", "notGameGuest"));
        }
        let conn = s
            .connections(None)
            .into_iter()
            .next()
            .ok_or_else(|| AppError::new(ErrorCode::Network, "host is not connected"))?;
        let dir = self.inner.env.pack_dir();
        tokio::fs::create_dir_all(&dir).await?;
        let name = format!("guest-{}-{}", s.room_id.0, uuid::Uuid::new_v4());
        let part = dir.join(format!("{name}.mrpack.part"));
        let res = tokio::select! {
            () = s.cancel.cancelled() => {
                Err(AppError::new(ErrorCode::Network, "the room was closed"))
            }
            () = sink.cancel_token().cancelled() => {
                Err(AppError::new(ErrorCode::Cancelled, "cancelled by user"))
            }
            r = fetch_pack(&conn, &part, sink) => r,
        };
        if let Err(e) = res {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }
        let done = dir.join(format!("{name}.mrpack"));
        tokio::fs::rename(&part, &done).await?;
        Ok(done.to_string_lossy().into_owned())
    }

    /// Guest: binds the room to `instance` (signature check, server list).
    async fn attach(&self, instance: InstanceId) -> AppResult<RoomState> {
        let _op = self.inner.op.lock().await;
        let s = self.require_session()?;
        if s.role != RoomRole::Guest || s.kind != RoomKind::Game {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "only guests of game rooms can attach an instance",
            )
            .detail("reason", "notGameGuest"));
        }
        let local = self.inner.env.instance_sig(instance).await?;
        if let Some(remote) = s.sig.as_ref() {
            check_sig(remote, &local)?;
        }
        let host_name = s
            .peers()
            .map
            .values()
            .find(|e| e.conn.is_some())
            .map(|e| e.peer.name.clone())
            .unwrap_or_else(|| "Host".into());
        let new = self
            .inner
            .env
            .game_dir(instance)
            .map(|d| servers::servers_dat(&d));
        let old = std::mem::replace(&mut *lock(&s.servers_dat), new.clone());
        if let Some(old) = old {
            remove_server_entry(old).await;
        }
        if let (Some(path), Some(addr)) = (new, s.local_addr) {
            add_server_entry(path, host_name, addr).await;
        }
        self.emit_state();
        Ok(s.state())
    }

    fn require_session(&self) -> AppResult<Arc<Session>> {
        self.inner
            .current()
            .ok_or_else(|| AppError::new(ErrorCode::NotFound, "not in a room"))
    }

    async fn leave_room(&self) -> AppResult<()> {
        let _op = self.inner.op.lock().await;
        let Some(s) = self.inner.current() else {
            return Ok(());
        };
        if self.inner.take_if(&s) {
            shutdown(&s).await;
            self.emit_state();
        }
        Ok(())
    }

    async fn chat(&self, text: &str) -> AppResult<ChatMessage> {
        let s = self.require_session()?;
        let text = text.trim();
        if text.is_empty() || text.chars().count() > MAX_CHAT_CHARS {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "chat message is empty or too long",
            )
            .detail("max", MAX_CHAT_CHARS.to_string()));
        }
        let msg = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            from_peer: s.my_id.clone(),
            from_name: s.my_name.clone(),
            text: text.to_owned(),
            sent_at: chrono::Utc::now().to_rfc3339(),
            via_relay: false,
        };
        let line = wire::encode(&ControlMsg::Chat {
            id: msg.id.clone(),
            text: msg.text.clone(),
            sent_at: msg.sent_at.clone(),
            from: Some(msg.from_peer.clone()),
            from_name: Some(msg.from_name.clone()),
        })?;
        s.broadcast(&line, None);
        Ok(msg)
    }

    fn datagram_limit(s: &Session) -> usize {
        s.connections(None)
            .iter()
            .filter_map(Connection::max_datagram_size)
            .min()
            .unwrap_or(MAX_DATAGRAM)
            .min(MAX_DATAGRAM)
    }

    /// Sends our voice activity to directly connected peers (the host relays
    /// guests' states to everyone). No-op when unchanged or outside a room.
    fn publish_voice_state(&self, speaking: bool, muted: bool) -> AppResult<()> {
        let Some(s) = self.inner.current() else {
            return Ok(());
        };
        {
            let mut v = lock(&s.voice);
            if *v == (speaking, muted) {
                return Ok(());
            }
            *v = (speaking, muted);
        }
        let line = wire::encode(&ControlMsg::VoiceState {
            speaking,
            muted,
            peer: None,
        })?;
        s.broadcast(&line, None);
        Ok(())
    }
}

#[async_trait]
impl RoomService for P2pRooms {
    async fn create(
        &self,
        instance: InstanceId,
        auth_mode: RoomAuthMode,
        password: Option<String>,
    ) -> AppResult<RoomState> {
        self.create_room(instance, auth_mode, password).await
    }

    async fn join(
        &self,
        code: &str,
        instance: Option<InstanceId>,
        password: Option<String>,
    ) -> AppResult<RoomState> {
        self.join_room(code, instance, password).await
    }

    async fn create_voice(&self, password: Option<String>) -> AppResult<RoomState> {
        self.create_voice_room(password).await
    }

    async fn share_pack(&self, instance: InstanceId) -> AppResult<RoomState> {
        let _op = self.inner.op.lock().await;
        if let Some(s) = self.inner.current() {
            if s.role == RoomRole::Host
                && s.kind == RoomKind::Game
                && s.host.as_ref().and_then(|h| h.instance) == Some(instance)
            {
                return Ok(s.state());
            }
            return Err(AppError::new(
                ErrorCode::Conflict,
                "already in another room",
            ));
        }
        self.create_room_locked(instance, RoomAuthMode::Yggdrasil, None)
            .await
    }

    async fn leave(&self) -> AppResult<()> {
        self.leave_room().await
    }

    async fn state(&self) -> AppResult<Option<RoomState>> {
        Ok(self.inner.current().map(|s| s.state()))
    }

    async fn kick(&self, peer_id: &str) -> AppResult<()> {
        self.kick_peer(peer_id).await
    }

    async fn send_chat(&self, text: &str) -> AppResult<ChatMessage> {
        self.chat(text).await
    }

    async fn download_host_pack(&self, sink: &dyn ProgressSink) -> AppResult<String> {
        self.download_pack(sink).await
    }

    async fn attach_instance(&self, instance: InstanceId) -> AppResult<RoomState> {
        self.attach(instance).await
    }
}

#[async_trait]
impl DatagramTransport for P2pRooms {
    async fn send(&self, to: Option<&str>, payload: &[u8]) -> AppResult<()> {
        let s = self.require_session()?;
        let limit = Self::datagram_limit(&s);
        if payload.len() > limit {
            return Err(AppError::new(ErrorCode::InvalidInput, "datagram too large")
                .detail("max", limit.to_string()));
        }
        let mut payload = payload.to_vec();
        if s.role == RoomRole::Host {
            if let Some(idx) = s.speaker_index(&s.my_id) {
                set_speaker(&mut payload, idx);
            }
        }
        // Guests reach other guests only through the host, which fans every
        // datagram out to the whole room; unicast needs a direct connection.
        match to {
            Some(id) => {
                let conn = s.peers().map.get(id).and_then(|e| e.conn.clone());
                let conn = conn.ok_or_else(|| {
                    AppError::new(ErrorCode::NotFound, "peer is not directly connected")
                        .detail("peerId", id)
                })?;
                conn.send_datagram(payload.into())
                    .map_err(|e| net_err("datagram", e))
            }
            None => {
                for conn in s.connections(None) {
                    let _ = conn.send_datagram(payload.clone().into());
                }
                Ok(())
            }
        }
    }

    async fn recv(&self) -> Option<(String, Vec<u8>)> {
        let s = self.inner.current()?;
        let mut rx = s.dgram_rx.lock().await;
        tokio::select! {
            () = s.cancel.cancelled() => None,
            m = rx.recv() => m,
        }
    }

    fn max_datagram_size(&self) -> usize {
        self.inner
            .current()
            .map(|s| Self::datagram_limit(&s))
            .unwrap_or(MAX_DATAGRAM)
    }

    async fn set_voice_state(&self, speaking: bool, muted: bool) -> AppResult<()> {
        self.publish_voice_state(speaking, muted)
    }
}

/// Speaker index of a voice datagram (`VoiceHeader`), if it is one.
fn speaker(data: &[u8]) -> Option<u8> {
    VoiceHeader::decode(data).ok().map(|(h, _)| h.speaker)
}

/// Overwrites the speaker byte of a voice datagram; other payloads are left as is.
fn set_speaker(data: &mut [u8], idx: u8) {
    if VoiceHeader::decode(data).is_ok() {
        if let Some(b) = data.get_mut(1) {
            *b = idx;
        }
    }
}

// ------------------------------------------------------------------ helpers

/// The integrated server's online mode follows the host account: a Yggdrasil
/// host runs online mode (offline guests get "Invalid session"), an offline
/// host runs offline mode (nobody is verified).
fn check_host_auth_mode(mode: RoomAuthMode, me: &Identity) -> AppResult<()> {
    let online_host = me.hub_token.is_some();
    match (mode, online_host) {
        (RoomAuthMode::Yggdrasil, false) => Err(AppError::new(
            ErrorCode::InvalidInput,
            "a yggdrasil room needs the host to play with a Yggdrasil account",
        )
        .detail("reason", "authModeMismatch")
        .detail("expected", "open")),
        (RoomAuthMode::Open, true) => Err(AppError::new(
            ErrorCode::InvalidInput,
            "the host plays with a Yggdrasil account, so the world runs in online mode; \
             offline guests would fail with \"Invalid session\"",
        )
        .detail("reason", "authModeMismatch")
        .detail("expected", "yggdrasil")),
        _ => Ok(()),
    }
}

fn password_locked(host: &HostCtx, remote: &str) -> bool {
    let fails = lock(&host.pw_fails);
    let Some((count, last)) = fails.get(remote) else {
        return false;
    };
    if *count < MAX_PASSWORD_FAILS {
        return false;
    }
    let exp = (*count - MAX_PASSWORD_FAILS).min(7);
    let lockout = PASSWORD_BACKOFF
        .saturating_mul(1u32 << exp)
        .min(PASSWORD_BACKOFF_MAX);
    last.elapsed() < lockout
}

fn note_password_failure(host: &HostCtx, remote: &str) {
    let mut fails = lock(&host.pw_fails);
    let e = fails
        .entry(remote.to_owned())
        .or_insert((0, Instant::now()));
    e.0 = e.0.saturating_add(1);
    e.1 = Instant::now();
}

fn normalize_uuid(u: &str) -> String {
    let compact: String = u
        .chars()
        .filter(|c| *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    format!("uuid:{compact}")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Closes an unused prebound endpoint.
async fn discard(pre: Option<Prebound>) {
    if let Some(Prebound { ep: Ok(ep), .. }) = pre {
        ep.close().await;
    }
}

fn same_relays(a: &[RelayUrl], b: &[RelayUrl]) -> bool {
    let set = |v: &[RelayUrl]| v.iter().map(ToString::to_string).collect::<HashSet<_>>();
    set(a) == set(b)
}

/// Guest: our entry on top of the instance's server list. Failures only
/// cost the convenience, never the room.
async fn add_server_entry(path: PathBuf, host_name: String, addr: SocketAddr) {
    let res =
        tokio::task::spawn_blocking(move || servers::add_entry(&path, &host_name, addr)).await;
    match res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("rooms: cannot add the room to servers.dat: {e}"),
        Err(e) => tracing::warn!("rooms: cannot add the room to servers.dat: {e}"),
    }
}

async fn remove_server_entry(path: PathBuf) {
    let res = tokio::task::spawn_blocking(move || servers::remove_entries(&path)).await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!("rooms: cannot clean servers.dat: {e}"),
        Err(e) => tracing::warn!("rooms: cannot clean servers.dat: {e}"),
    }
}

async fn shutdown(s: &Session) {
    s.cancel.cancel();
    let dat = lock(&s.servers_dat).take();
    if let Some(path) = dat {
        remove_server_entry(path).await;
    }
    if let Some(h) = &s.host {
        if let Some(p) = h.pack.lock().await.take() {
            let _ = tokio::fs::remove_file(&p.path).await;
        }
    }
    let conns = {
        let mut p = s.peers();
        let conns: Vec<Connection> = p.map.values().filter_map(|e| e.conn.clone()).collect();
        p.map.clear();
        p.order.clear();
        conns
    };
    for c in conns {
        c.close(1u32.into(), reasons::CLOSED.as_bytes());
    }
    if let Some(h) = &s.host {
        let close = h.hub.close_room(s.room_id, &h.host_token);
        if let Ok(Err(e)) = tokio::time::timeout(Duration::from_secs(5), close).await {
            tracing::debug!("rooms: hub close failed: {}", e.message);
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), s.endpoint.close()).await;
}

async fn reject(conn: &Connection, send: &mut SendStream, reason: &str) -> AppResult<()> {
    if let Ok(line) = wire::encode(&ControlMsg::Kick {
        reason: reason.to_owned(),
    }) {
        let _ = send.write_all(line.as_bytes()).await;
        let _ = send.finish();
    }
    // Let the guest read the reason and close first.
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
    conn.close(1u32.into(), reason.as_bytes());
    Err(AppError::new(ErrorCode::PermissionDenied, "peer rejected").detail("reason", reason))
}

fn kick_error(reason: &str) -> AppError {
    let (code, msg) = match reason {
        reasons::BAD_PASSWORD => (ErrorCode::PermissionDenied, "wrong room password"),
        reasons::RATE_LIMITED => (ErrorCode::RateLimited, "too many wrong passwords"),
        reasons::BAD_TOKEN => (ErrorCode::PermissionDenied, "room ticket rejected by host"),
        reasons::BANNED => (
            ErrorCode::PermissionDenied,
            "you were kicked from this room",
        ),
        reasons::ROOM_FULL => (ErrorCode::Conflict, "room is full"),
        reasons::PROTOCOL => (ErrorCode::Conflict, "incompatible launcher version"),
        _ => (ErrorCode::PermissionDenied, "rejected by host"),
    };
    AppError::new(code, msg).detail("reason", reason)
}

fn check_sig(remote: &InstanceSig, local: &InstanceSig) -> AppResult<()> {
    if remote == local {
        return Ok(());
    }
    let mut e = AppError::new(ErrorCode::Conflict, "instance does not match the room");
    if remote.mc != local.mc {
        e = e
            .detail("expectedMc", &remote.mc)
            .detail("actualMc", &local.mc);
    }
    if remote.loader != local.loader || remote.loader_version != local.loader_version {
        e = e
            .detail(
                "expectedLoader",
                format!(
                    "{:?} {}",
                    remote.loader,
                    remote.loader_version.as_deref().unwrap_or("")
                ),
            )
            .detail(
                "actualLoader",
                format!(
                    "{:?} {}",
                    local.loader,
                    local.loader_version.as_deref().unwrap_or("")
                ),
            );
    }
    if remote.mods_hash != local.mods_hash {
        e = e.detail("mods", "mismatch");
    }
    Err(e)
}

fn apply_welcome(
    p: &mut Peers,
    order: Vec<String>,
    names: Vec<String>,
    my_id: &str,
    host_key: &str,
) {
    p.map
        .retain(|id, e| id == host_key || e.conn.is_some() || order.contains(id));
    let (path, rtt) = p
        .map
        .get(host_key)
        .map(|e| (e.peer.path, e.peer.rtt_ms))
        .unwrap_or((PathKind::Connecting, None));
    for (i, id) in order.iter().enumerate() {
        // Empty: a vacated speaker slot.
        if id.is_empty() || id == my_id {
            continue;
        }
        let given = names.get(i).map(|n| clean_name(n));
        if let Some(e) = p.map.get_mut(id) {
            if let Some(name) = given {
                e.peer.name = name;
            }
            continue;
        }
        let name = given.unwrap_or_else(|| id.chars().take(8).collect());
        p.map.insert(
            id.clone(),
            PeerEntry {
                peer: Peer {
                    peer_id: id.clone(),
                    name,
                    uuid: None,
                    path,
                    rtt_ms: rtt,
                    speaking: false,
                    muted: false,
                },
                conn: None,
                tx: None,
                ban_uuid: None,
            },
        );
    }
    p.order = order;
}

fn spawn_writer(conn: Connection, mut send: SendStream, mut rx: control::Receiver) {
    tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if send.write_all(line.as_bytes()).await.is_err() {
                conn.close(0u32.into(), b"control writer closed");
                return;
            }
        }
        let _ = send.finish();
    });
}

/// Size and SHA-256 (hex) of a file.
async fn file_sha256(path: &std::path::Path) -> AppResult<(u64, String)> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        size += u64::try_from(n).unwrap_or(0);
    }
    Ok((size, hex::encode(h.finalize())))
}

fn host_too_old() -> AppError {
    AppError::new(
        ErrorCode::NotImplemented,
        "the host's launcher is too old to share its modpack",
    )
    .detail("reason", "hostTooOld")
}

fn pack_reply_error(reason: &str) -> AppError {
    match reason {
        "unsupported" => host_too_old(),
        "too_large" => AppError::new(ErrorCode::InvalidInput, "the host's modpack is too large")
            .detail("reason", "packTooLarge"),
        "not_game_room" => AppError::new(ErrorCode::InvalidInput, "the room has no modpack")
            .detail("reason", "notGameRoom"),
        _ => AppError::new(ErrorCode::Internal, "the host could not export its modpack")
            .detail("reason", "hostExportFailed"),
    }
}

/// Guest: one pack request on a fresh stream; writes the verified file to
/// `part`.
async fn fetch_pack(
    conn: &Connection,
    part: &std::path::Path,
    sink: &dyn ProgressSink,
) -> AppResult<()> {
    sink.progress(0, None, "rooms.packExport");
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|e| net_err("pack stream", e))?;
    let open = wire::encode(&StreamOpen::Pack {
        version: PACK_VERSION,
    })?;
    // Older hosts reset unknown streams (or every stream while their world
    // is closed) without a reply; a live connection then means "too old".
    if let Err(e) = send.write_all(open.as_bytes()).await {
        if conn.close_reason().is_none() {
            tracing::debug!("rooms: pack request refused: {e}");
            return Err(host_too_old());
        }
        return Err(net_err("pack stream", e));
    }
    let _ = send.finish();
    let reply = tokio::time::timeout(
        PACK_REPLY_TIMEOUT,
        wire::read_line_unbuffered(&mut recv, MAX_OPEN_LINE),
    )
    .await
    .map_err(|_| timeout_err("pack export"))?;
    let line = match reply {
        Ok(l) => l,
        Err(e) if conn.close_reason().is_none() => {
            tracing::debug!("rooms: no pack reply: {}", e.message);
            return Err(host_too_old());
        }
        Err(e) => return Err(net_err("host disconnected", e.message)),
    };
    let (size, sha256) = match serde_json::from_str::<PackReply>(&line).map_err(wire::proto_err)? {
        PackReply::Ready { size, sha256 } => (size, sha256),
        PackReply::Error { reason } => return Err(pack_reply_error(&reason)),
    };
    if size > MAX_PACK_BYTES {
        return Err(pack_reply_error("too_large"));
    }
    let mut file = tokio::fs::File::create(part).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let (mut done, mut shown) = (0u64, 0u64);
    sink.progress(0, Some(size), "rooms.packDownload");
    while done < size {
        sink.checkpoint().await?;
        let want = usize::try_from(size - done).map_or(buf.len(), |r| r.min(buf.len()));
        let n = match recv.read(&mut buf[..want]).await {
            Ok(Some(n)) => n,
            Ok(None) => return Err(net_err("pack transfer", "host closed the stream early")),
            Err(e) => return Err(net_err("pack transfer", e)),
        };
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).await?;
        done += u64::try_from(n).unwrap_or(0);
        if done - shown >= 1 << 20 || done == size {
            sink.progress(done, Some(size), "rooms.packDownload");
            shown = done;
        }
    }
    file.flush().await?;
    drop(file);
    if hex::encode(hasher.finalize()) != sha256.to_ascii_lowercase() {
        return Err(
            AppError::new(ErrorCode::HashMismatch, "the host's modpack is corrupted")
                .detail("expected", sha256),
        );
    }
    Ok(())
}

/// Host: one game connection to the world's LAN port.
async fn serve_game_stream(mut send: SendStream, recv: RecvStream, port: u16) {
    match TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
        Ok(tcp) => pipe(tcp, send, recv).await,
        Err(_) => {
            let _ = send.reset(1u32.into());
        }
    }
}
/// Guest: each local TCP connection becomes one bi-stream to the host.
async fn guest_tunnel(listener: TcpListener, conn: Connection, cancel: CancellationToken) {
    loop {
        let tcp = tokio::select! {
            () = cancel.cancelled() => return,
            a = listener.accept() => match a {
                Ok((tcp, _)) => tcp,
                Err(_) => continue,
            },
        };
        let conn = conn.clone();
        tokio::spawn(async move {
            let Ok((mut send, recv)) = conn.open_bi().await else {
                return;
            };
            let Ok(open) = wire::encode(&StreamOpen::Game) else {
                return;
            };
            if send.write_all(open.as_bytes()).await.is_err() {
                return;
            }
            pipe(tcp, send, recv).await;
        });
    }
}

async fn pipe(tcp: TcpStream, mut send: SendStream, mut recv: RecvStream) {
    let _ = tcp.set_nodelay(true);
    let (mut r, mut w) = tcp.into_split();
    let up = async {
        let _ = tokio::io::copy(&mut r, &mut send).await;
        let _ = send.finish();
    };
    let down = async {
        let _ = tokio::io::copy(&mut recv, &mut w).await;
        let _ = w.shutdown().await;
    };
    tokio::join!(up, down);
}

fn path_info(conn: &Connection) -> (PathKind, Option<u32>) {
    let paths = conn.paths();
    let selected = paths.iter().find(|p| p.is_selected());
    match selected {
        Some(p) => {
            let kind = if p.is_relay() {
                PathKind::Relay
            } else {
                PathKind::Direct
            };
            let rtt = u32::try_from(p.rtt().as_millis()).unwrap_or(u32::MAX);
            (kind, Some(rtt))
        }
        None => (PathKind::Connecting, None),
    }
}

fn significant(peer: &Peer, kind: PathKind, rtt: Option<u32>) -> bool {
    if peer.path != kind {
        return true;
    }
    match (peer.rtt_ms, rtt) {
        (Some(a), Some(b)) => a.abs_diff(b) >= 5,
        (a, b) => a.is_some() != b.is_some(),
    }
}

fn ekm(conn: &Connection, room_id: RoomId) -> AppResult<[u8; 32]> {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, wire::EKM_LABEL, room_id.0.as_bytes())
        .map_err(|_| AppError::internal("tls keying material export failed"))?;
    Ok(out)
}

fn clean_name(name: &str) -> String {
    let n: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let n = n.trim();
    if n.is_empty() {
        "Player".into()
    } else {
        n.to_owned()
    }
}

fn net_err(what: &str, e: impl fmt::Display) -> AppError {
    AppError::new(ErrorCode::Network, format!("{what}: {e}"))
}

fn timeout_err(stage: &str) -> AppError {
    AppError::new(ErrorCode::Network, format!("p2p {stage} timed out")).detail("reason", "timeout")
}

#[cfg(test)]
#[path = "room_isolation_tests.rs"]
mod isolation_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use lc_types::version::LoaderKind;

    fn sig(mods: &str) -> InstanceSig {
        InstanceSig {
            mc: "1.21.1".into(),
            loader: LoaderKind::Fabric,
            loader_version: Some("0.16.0".into()),
            mods_hash: mods.into(),
        }
    }

    #[test]
    fn sig_mismatch_is_conflict_with_details() {
        assert!(check_sig(&sig("a"), &sig("a")).is_ok());
        let e = check_sig(&sig("a"), &sig("b")).unwrap_err();
        assert_eq!(e.code, ErrorCode::Conflict);
        assert_eq!(e.details.unwrap()["mods"], "mismatch");
    }

    #[test]
    fn kick_reasons_map_to_codes() {
        assert_eq!(
            kick_error(reasons::BAD_PASSWORD).code,
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            kick_error(reasons::RATE_LIMITED).code,
            ErrorCode::RateLimited
        );
        assert_eq!(kick_error(reasons::ROOM_FULL).code, ErrorCode::Conflict);
    }

    #[test]
    fn host_auth_mode_must_match_account() {
        let offline = Identity {
            name: "a".into(),
            uuid: None,
            hub_token: None,
        };
        let online = Identity {
            hub_token: Some(Secret::new("t")),
            ..offline.clone()
        };
        assert!(check_host_auth_mode(RoomAuthMode::Open, &offline).is_ok());
        assert!(check_host_auth_mode(RoomAuthMode::Yggdrasil, &online).is_ok());
        let e = check_host_auth_mode(RoomAuthMode::Yggdrasil, &offline).unwrap_err();
        assert_eq!(e.details.unwrap()["expected"], "open");
        let e = check_host_auth_mode(RoomAuthMode::Open, &online).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidInput);
        assert_eq!(e.details.unwrap()["expected"], "yggdrasil");
    }

    #[test]
    fn pack_reasons_map_to_errors() {
        let r = |x: &str| pack_reply_error(x).details.unwrap()["reason"].clone();
        assert_eq!(r("unsupported"), "hostTooOld");
        assert_eq!(
            pack_reply_error("unsupported").code,
            ErrorCode::NotImplemented
        );
        assert_eq!(r("too_large"), "packTooLarge");
        assert_eq!(r("not_game_room"), "notGameRoom");
        assert_eq!(r("export_failed"), "hostExportFailed");
    }

    #[test]
    fn uuids_normalize() {
        assert_eq!(
            normalize_uuid("ABCD-ef"),
            normalize_uuid("abcdef"),
            "dashes and case are ignored"
        );
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  \u{7}Steve\n "), "Steve");
        assert_eq!(clean_name(""), "Player");
        assert_eq!(clean_name(&"x".repeat(100)).len(), MAX_NAME_CHARS);
    }

    #[test]
    fn welcome_names_are_applied() {
        let mut p = Peers::default();
        apply_welcome(
            &mut p,
            vec!["host".into(), "me".into(), "g2".into()],
            vec!["Hosty".into(), "Me".into(), "Alex".into()],
            "me",
            "host",
        );
        assert_eq!(p.map["host"].peer.name, "Hosty");
        assert_eq!(p.map["g2"].peer.name, "Alex");
        assert!(!p.map.contains_key("me"));
        apply_welcome(
            &mut p,
            vec!["host".into(), "me".into()],
            vec![],
            "me",
            "host",
        );
        assert!(!p.map.contains_key("g2"));
    }

    #[test]
    fn rtt_jitter_is_ignored() {
        let mut p = Peer {
            peer_id: "a".into(),
            name: "a".into(),
            uuid: None,
            path: PathKind::Direct,
            rtt_ms: Some(40),
            speaking: false,
            muted: false,
        };
        assert!(!significant(&p, PathKind::Direct, Some(42)));
        assert!(significant(&p, PathKind::Direct, Some(60)));
        assert!(significant(&p, PathKind::Relay, Some(40)));
        p.rtt_ms = None;
        assert!(significant(&p, PathKind::Direct, Some(40)));
    }
}
