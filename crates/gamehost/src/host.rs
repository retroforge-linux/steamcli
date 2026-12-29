//! Answers one running game's Steam calls (from SteamInRust's `client/src/session.rs`:
//! `ipc_call`, `ipc_session` and the CM message routing, for one game per steamcli process).
//!
//! The game's steamclient.so asks over the [`Server`] socket; each [`Call`] is answered here
//! from steamcli's signed-in CM session. Without one (no network, or the connection dropped),
//! a game still starts: the account comes from the last online start, stats changed meanwhile
//! are kept in [`offline`] and sent once a connection comes back, as is the time played.

use crate::keyboard::Keyboard;
use crate::protocol::{self, Reply, Request};
use crate::server::{Call, Server};
use crate::steam::{self, SharedAuth};
use crate::{AppId, SteamId, gameserver, offline};
use futures_util::{StreamExt, stream};
use net::{Connection, Packet, emsg, eresult};
use proto::*;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;
use steamcli_core::Session;
use tokio::sync::mpsc;

/// `ClientGamesPlayedWithDataBlob`: the message Steam's client sends. With the
/// older `ClientGamesPlayed` (742) Steam marks you "In-Game" but shows no game.
const CLIENT_GAMES_PLAYED_WITH_DATA_BLOB: u32 = 5410;
const OS_TYPE_WIN11: u32 = 20;
/// Persona fields asked for friends: status, name, game, avatar, rich presence.
const PERSONA_FLAGS: u32 = 1 | 2 | 16 | 64 | 256 | 4096;
const PERSONA_ONLINE: u32 = 1;
/// EResult `NoConnection`: the stats never reached Steam.
const NO_CONNECTION: i32 = 3;
/// Steam's "?" avatar, for players we know nothing about.
const DEFAULT_AVATAR: &str = "fef49e7fa7e1997310d705b2a6158ff8dc1cdfeb";
/// How long after losing Steam to try again, and between tries.
const RECONNECT_AFTER: Duration = Duration::from_secs(30);
const RECONNECT_EVERY: Duration = Duration::from_secs(120);
/// DLC names fetched at once.
const DLC_IN_FLIGHT: usize = 8;

/// The game being run.
pub struct Game {
    pub app_id: AppId,
    /// `<library>/steamapps/common/<dir>`.
    pub install_dir: PathBuf,
    /// The folder holding `userdata/<account>/<app>` (the library root).
    pub steam_root: PathBuf,
}

#[derive(Debug, Clone, Default)]
struct Persona {
    name: String,
    state: u32,
    game: AppId,
    avatar_hash: Option<String>,
}

pub struct Host {
    game: Game,
    ipc: Server,
    token: String,
    session: Option<Session>,
    me: SteamId,
    account: String,
    persona_name: String,
    country: String,
    cell_id: u32,
    owned: Vec<AppId>,
    dlc: Vec<(AppId, String)>,
    /// Friends and pending requests: EFriendRelationship by Steam id.
    friends: HashMap<SteamId, u32>,
    personas: HashMap<SteamId, Persona>,
    auth: SharedAuth,
    servers: gameserver::Hosts,
    /// Play Steam hasn't seen: (unix start, whether the game started offline).
    unconnected: Option<(u64, bool)>,
    /// The saved login's refresh token: Steam trades it for a web API access token when a
    /// game needs one (inventory item definitions).
    refresh_token: String,
    keyboard: Keyboard,
}

impl Host {
    /// The socket for one game, before it starts. `runtime_dir` holds the socket's private
    /// folder; `config_dir` the offline cache. Give the game [`Host::env_value`] as
    /// `STEAMINRUST_IPC`, then [`Host::run`] it.
    pub fn new(
        game: Game,
        steam_id: SteamId,
        account: &str,
        runtime_dir: &Path,
        config_dir: &Path,
    ) -> std::io::Result<(Host, mpsc::UnboundedReceiver<Call>)> {
        offline::set_root(config_dir);
        let (ipc, calls) = Server::start(runtime_dir)?;
        let token = ipc.register(game.app_id);
        // Until a connection says otherwise: what the last online start knew.
        let snap = offline::load_snapshot(steam_id, game.app_id).unwrap_or_default();
        let host = Host {
            ipc,
            token,
            session: None,
            me: steam_id,
            account: account.to_string(),
            persona_name: snap.persona_name,
            country: snap.country,
            cell_id: 0,
            owned: if snap.owned.is_empty() {
                vec![game.app_id]
            } else {
                snap.owned
            },
            dlc: snap.dlc,
            friends: snap
                .friends
                .iter()
                .map(|f| (f.steam_id, f.relationship))
                .collect(),
            personas: snap
                .friends
                .iter()
                .map(|f| {
                    (
                        f.steam_id,
                        Persona {
                            name: f.name.clone(),
                            ..Default::default()
                        },
                    )
                })
                .collect(),
            auth: steam::Auth::new(0),
            servers: gameserver::Hosts::default(),
            unconnected: None,
            refresh_token: String::new(),
            keyboard: Keyboard::default(),
            game,
        };
        Ok((host, calls))
    }

    /// The saved login's refresh token, for web API access tokens (see [`web_token`]).
    pub fn set_refresh_token(&mut self, token: &str) {
        self.refresh_token = token.to_string();
    }

    /// Where the frontend that shows keyboards listens (see [`crate::keyboard`]).
    pub fn set_text_input(&mut self, socket: PathBuf) {
        self.keyboard = Keyboard::new(socket);
    }

    /// `STEAMINRUST_IPC` for the game: `<socket>|<token>`.
    pub fn env_value(&self) -> String {
        self.ipc.env_value(&self.token)
    }

    /// Take a freshly signed-in session before the game starts: what the account owns, the
    /// game's DLC, then the same as a reconnect. Call before [`Host::run`].
    pub async fn start_online(&mut self, mut session: Session) -> steamcli_core::Result<()> {
        let licenses = steamcli_core::library::licenses(&mut session).await?;
        let owned = steamcli_core::library::owned_app_ids(&session, &licenses).await?;
        let left_out = disabled_dlc(&self.game);
        self.dlc = owned_dlc(session.connection(), self.game.app_id, &owned)
            .await
            .into_iter()
            .filter(|d| !left_out.contains(&d.0))
            .collect();
        let mut owned: Vec<AppId> = owned.into_iter().collect();
        owned.sort_unstable();
        self.owned = owned;
        self.connected(session);
        Ok(())
    }

    /// Run the game until it exits. `reconnect` signs in again after the connection is lost
    /// (`None`: still no Steam); it runs in the background, so the game is answered meanwhile.
    pub async fn run<F, Fut>(
        mut self,
        mut calls: mpsc::UnboundedReceiver<Call>,
        mut child: tokio::process::Child,
        reconnect: F,
    ) -> std::io::Result<ExitStatus>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Session>> + Send + 'static,
    {
        use tokio::signal::unix::{SignalKind, signal};
        let reconnect = std::sync::Arc::new(reconnect);
        let (back_tx, mut back) = mpsc::unbounded_channel::<Option<Session>>();
        let mut retry_at = None;
        if self.session.is_none() {
            retry_at = Some(tokio::time::Instant::now() + RECONNECT_AFTER);
            self.unconnected = Some((unix_now(), true));
            tracing::info!(
                "starting app {} without Steam: stats and play time are kept here",
                self.game.app_id
            );
        }
        let mut term = signal(SignalKind::terminate())?;
        let mut hangup = signal(SignalKind::hangup())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut exited: Option<ExitStatus> = None;
        let (last_tx, mut last) = tokio::sync::oneshot::channel::<()>();
        let mut last_tx = Some(last_tx);
        let status = loop {
            tokio::select! {
                status = child.wait(), if exited.is_none() => {
                    let status = status?;
                    exited = Some(status);
                    // A game's program may start the game proper and exit (a launcher): with
                    // `adopt_orphans`, its processes are ours, and the game ends with the last.
                    if let Some(tx) = last_tx.take() {
                        tokio::task::spawn_blocking(move || {
                            wait_orphans();
                            let _ = tx.send(());
                        });
                    }
                }
                _ = &mut last, if exited.is_some() => break exited.expect("set before"),
                Some(call) = calls.recv() => self.call(call),
                msg = next_message(&mut self.session) => match msg {
                    Some(p) => self.handle(p),
                    None => {
                        self.lost();
                        retry_at = Some(tokio::time::Instant::now() + RECONNECT_AFTER);
                    }
                },
                _ = sleep_until(retry_at) => {
                    retry_at = None;
                    let (reconnect, tx) = (reconnect.clone(), back_tx.clone());
                    tokio::spawn(async move {
                        let _ = tx.send(reconnect().await);
                    });
                }
                Some(s) = back.recv() => match s {
                    Some(s) => self.connected(s),
                    None => retry_at = Some(tokio::time::Instant::now() + RECONNECT_EVERY),
                },
                // The game goes first; this process ends with it.
                _ = term.recv() => forward(&child, libc::SIGTERM),
                _ = hangup.recv() => forward(&child, libc::SIGHUP),
                _ = interrupt.recv() => forward(&child, libc::SIGINT),
            }
        };
        self.finish().await;
        Ok(status)
    }

    /// Download and update the game's subscribed Workshop items before it starts, as Steam
    /// does (the game finds them installed and current). Nothing to do offline.
    pub async fn sync_workshop(&self) -> Option<crate::workshop::Report> {
        let session = self.session.as_ref()?;
        let app = self.game.app_id;
        let report = crate::workshop::sync_with_progress(
            session.connection(),
            self.me,
            app,
            &self.game.steam_root,
            self.cell_id,
            Vec::new(),
            |done, total, title| {
                tracing::info!("Workshop: {title} ({} of {total})", done + 1);
            },
        )
        .await;
        match report {
            Ok(r) => {
                for (id, title, why) in &r.failed {
                    tracing::warn!("Workshop item {id} ({title}) not downloaded: {why}");
                }
                Some(r)
            }
            Err(e) => {
                tracing::warn!("Workshop items of app {app} not checked: {e}");
                None
            }
        }
    }

    /// Signed in (at start, or again after losing Steam): now playing, friends, and what
    /// was kept while offline.
    fn connected(&mut self, session: Session) {
        let conn = session.connection().clone();
        self.me = session.steam_id;
        self.cell_id = session.cell_id;
        self.country = session.country.clone();
        self.auth = steam::Auth::new(session.public_ip);
        self.session = Some(session);
        if let Some((start, offline_mode)) = self.unconnected.take() {
            offline::record_play(
                self.me,
                offline::PlaySession {
                    app_id: self.game.app_id,
                    start,
                    seconds: unix_now().saturating_sub(start),
                    offline: offline_mode,
                    reported: false,
                },
            );
        }
        tracing::info!("app {}: connected to Steam", self.game.app_id);
        let _ = conn.send(
            emsg::CLIENT_CHANGE_STATUS,
            &CMsgClientChangeStatus {
                persona_state: Some(PERSONA_ONLINE),
                persona_set_by_user: Some(true),
                ..Default::default()
            },
        );
        let mut ids: Vec<SteamId> = self.friends.keys().copied().collect();
        ids.push(self.me);
        let _ = conn.send(
            emsg::CLIENT_REQUEST_FRIEND_DATA,
            &CMsgClientRequestFriendData {
                persona_state_requested: Some(PERSONA_FLAGS),
                friends: ids,
            },
        );
        games_played(&conn, Some(self.game.app_id));
        let me = self.me;
        tokio::spawn(async move { flush_offline(&conn, me).await });
    }

    /// The connection is gone: the game keeps running; its time from now on is kept here.
    fn lost(&mut self) {
        if self.session.take().is_some() {
            tracing::warn!(
                "app {}: lost the connection to Steam; continuing offline",
                self.game.app_id
            );
            self.unconnected = Some((unix_now(), false));
        }
    }

    /// The game has exited: stop playing, keep or send its time, sign off.
    async fn finish(&mut self) {
        let app_id = self.game.app_id;
        self.servers.stop(&self.token);
        self.ipc.forget(&self.token);
        if let Some((start, offline_mode)) = self.unconnected.take() {
            offline::record_play(
                self.me,
                offline::PlaySession {
                    app_id,
                    start,
                    seconds: unix_now().saturating_sub(start),
                    offline: offline_mode,
                    reported: false,
                },
            );
        }
        if let Some(session) = self.session.take() {
            let conn = session.connection().clone();
            steam::game_closed(&conn, &self.auth, app_id);
            games_played(&conn, None);
            session.log_off().await;
        }
    }

    /// A message Steam sent on its own.
    fn handle(&mut self, p: Packet) {
        match p.emsg {
            steam::EMSG_MMS_LOBBY_DATA
            | steam::EMSG_MMS_LOBBY_CHAT
            | steam::EMSG_MMS_USER_JOINED_LOBBY
            | steam::EMSG_MMS_USER_LEFT_LOBBY
            | steam::EMSG_MMS_LOBBY_GAME_SERVER_SET
            | steam::EMSG_P2P_CONNECTION_INFO => {
                // Lobby changes, lobby chat and P2P signals for the game.
                if let Some((app_id, event)) = steam::game_event(&p) {
                    self.ipc.push(app_id, event);
                }
            }
            steam::EMSG_GAME_CONNECT_TOKENS => {
                if let Ok(m) = p.body::<CMsgClientGameConnectTokens>() {
                    self.auth.lock().unwrap().add_tokens(&m);
                }
            }
            steam::EMSG_AUTH_LIST_ACK => {
                if let Ok(m) = p.body::<CMsgClientAuthListAck>() {
                    self.auth.lock().unwrap().on_ack(&m);
                }
            }
            steam::EMSG_TICKET_AUTH_COMPLETE => {
                if let Ok(m) = p.body::<CMsgClientTicketAuthComplete>() {
                    self.auth.lock().unwrap().on_auth_complete(&m);
                }
            }
            emsg::CLIENT_ACCOUNT_INFO => {
                if let Ok(info) = p.body::<CMsgClientAccountInfo>()
                    && !info.persona_name().is_empty()
                {
                    self.persona_name = info.persona_name().to_string();
                }
            }
            emsg::CLIENT_FRIENDS_LIST => {
                if let Ok(list) = p.body::<CMsgClientFriendsList>() {
                    self.friends_list(&list);
                }
            }
            emsg::CLIENT_PERSONA_STATE => {
                if let Ok(msg) = p.body::<CMsgClientPersonaState>() {
                    self.persona_state(msg);
                }
            }
            emsg::CLIENT_LOGGED_OFF => self.lost(),
            _ => {}
        }
    }

    fn friends_list(&mut self, list: &CMsgClientFriendsList) {
        if !list.bincremental() {
            self.friends.clear();
        }
        let mut new_ids = Vec::new();
        for f in &list.friends {
            let id = f.ulfriendid();
            // The list carries groups too; only people count here.
            if !is_individual(id) {
                continue;
            }
            match f.efriendrelationship() {
                0 => {
                    self.friends.remove(&id);
                }
                rel => {
                    if self.personas.get(&id).is_none_or(|p| p.name.is_empty()) {
                        new_ids.push(id);
                    }
                    self.friends.insert(id, rel);
                }
            }
        }
        if let (false, Some(s)) = (new_ids.is_empty(), &self.session) {
            let _ = s.connection().send(
                emsg::CLIENT_REQUEST_FRIEND_DATA,
                &CMsgClientRequestFriendData {
                    persona_state_requested: Some(PERSONA_FLAGS),
                    friends: new_ids,
                },
            );
        }
    }

    fn persona_state(&mut self, msg: CMsgClientPersonaState) {
        for f in msg.friends {
            let id = f.friendid();
            let entry = self.personas.entry(id).or_default();
            if let Some(n) = f.player_name {
                entry.name = n;
            }
            if let Some(s) = f.persona_state {
                entry.state = s;
            }
            if let Some(g) = f.game_played_app_id {
                entry.game = g;
            }
            // Some games only fill the 64-bit game id (app id in the low 24 bits).
            if entry.game == 0
                && let Some(gid) = f.gameid.filter(|g| *g != 0 && (*g >> 56) == 0)
            {
                entry.game = (gid & 0xFF_FFFF) as AppId;
            }
            if let Some(h) = f.avatar_hash.filter(|h| h.iter().any(|b| *b != 0)) {
                entry.avatar_hash = Some(h.iter().map(|b| format!("{b:02x}")).collect());
            }
            if id == self.me && !entry.name.is_empty() {
                self.persona_name = entry.name.clone();
            }
        }
    }

    /// What `SteamAPI_Init` learns about the player and the game.
    fn session_for(&self, app_id: AppId) -> protocol::Session {
        let (language, beta, build_id) = steam::manifest_info(app_id, &self.game.install_dir);
        protocol::Session {
            app_id,
            steam_id: self.me,
            account: self.account.clone(),
            persona_name: self.my_name(),
            country: self.country.clone(),
            game_language: language.unwrap_or_else(|| "english".into()),
            ui_language: steam::steam_ui_language().unwrap_or_else(|| "english".into()),
            level: 0,
            owned: self.owned.clone(),
            dlc: self.dlc.clone(),
            friends: self
                .friends
                .iter()
                .map(|(id, rel)| {
                    let p = self.personas.get(id);
                    protocol::Friend {
                        steam_id: *id,
                        name: p.map(|p| p.name.clone()).unwrap_or_default(),
                        state: p.map(|p| p.state).unwrap_or(0),
                        relationship: *rel,
                        game: p.map(|p| p.game).unwrap_or(0),
                    }
                })
                .collect(),
            install_dir: self.game.install_dir.to_string_lossy().into_owned(),
            steam_root: self.game.steam_root.to_string_lossy().into_owned(),
            build_id,
            beta,
            stats: None,
            offline: self.session.is_none(),
            depots: installed_depots(&self.game, app_id),
        }
    }

    fn call(&mut self, call: Call) {
        let Call {
            app_id,
            token,
            pid,
            req,
            reply,
        } = call;
        // A game server has its own sign-in and connection to Steam.
        if is_game_server(&req) {
            return self
                .servers
                .call(&self.ipc, app_id, &token, pid, req, reply);
        }
        // The keyboard is the frontend's: Steam isn't needed.
        let req = match req {
            Request::TextInput { input } => {
                let game = self.ipc.pusher(&token);
                return self.keyboard.show(app_id, pid, input, game, reply);
            }
            Request::TextInputClose { floating } => {
                let _ = reply.send(match self.keyboard.close(floating) {
                    true => Reply::Ok,
                    false => Reply::Err {
                        message: "no keyboard is open".into(),
                    },
                });
                return;
            }
            req => req,
        };
        let Some(conn) = self.session.as_ref().map(|s| s.connection().clone()) else {
            let _ = reply.send(self.answer_offline(app_id, pid, req));
            return;
        };
        let me = self.me;
        match req {
            Request::Hello => {
                tracing::info!("app {app_id} (pid {pid}) connected to steamcli's steamclient");
                let session = self.session_for(app_id);
                offline::save_snapshot(me, app_id, &session);
                let language = session.game_language.clone();
                tokio::spawn(async move {
                    let mut session = session;
                    let badges = async {
                        conn.call::<_, CPlayerGetGameBadgeLevelsResponse>(
                            "Player.GetGameBadgeLevels#1",
                            &CPlayerGetGameBadgeLevelsRequest { appid: Some(0) },
                        )
                        .await
                        .ok()
                        .map(|r| r.player_level())
                    };
                    let (stats, level) =
                        tokio::join!(steam::user_stats(&conn, app_id, me, &language), badges);
                    let mut cached = offline::load_stats(me, app_id);
                    match stats {
                        // Changes from an offline session not sent yet still count.
                        Ok(s) if !cached.pending.is_empty() || cached.reset => {
                            cached.stats = Some(s);
                            session.stats = offline::offline_view(&cached);
                        }
                        Ok(s) => {
                            offline::remember_stats(me, app_id, &s);
                            session.stats = Some(s);
                        }
                        Err(e) => {
                            tracing::info!("no stats for {app_id}: {e}");
                            session.stats = offline::offline_view(&cached);
                        }
                    }
                    session.level = level.unwrap_or(0);
                    let _ = reply.send(Reply::Hello(Box::new(session)));
                });
            }
            Request::UserStats { steam_id } => {
                let language = steam::manifest_info(app_id, &self.game.install_dir)
                    .0
                    .unwrap_or_else(|| "english".into());
                tokio::spawn(async move {
                    let result = steam::user_stats(&conn, app_id, steam_id, &language).await;
                    let _ = reply.send(Reply::Stats { result });
                });
            }
            Request::StoreStats { stats, crc, reset } => {
                tokio::spawn(async move {
                    let (mut result, crc) =
                        steam::store_stats(&conn, app_id, me, &stats, crc, reset).await;
                    tracing::info!(
                        "app {app_id} stored {} stat(s): result {result}",
                        stats.len()
                    );
                    if result == NO_CONNECTION {
                        // The connection is gone: keep them for later, like Steam.
                        offline::store_offline(me, app_id, &stats, reset);
                        result = eresult::OK;
                    }
                    let _ = reply.send(Reply::Stored {
                        eresult: result,
                        crc,
                    });
                });
            }
            Request::RichPresence { pairs } => {
                steam::rich_presence(&conn, &pairs);
                let _ = reply.send(Reply::Ok);
            }
            Request::CurrentPlayers => {
                tokio::spawn(async move {
                    let count = steam::current_players(&conn, app_id).await;
                    let _ = reply.send(Reply::Players { count });
                });
            }
            Request::AuthTicket { identity } => {
                let auth = self.auth.clone();
                tokio::spawn(async move {
                    if !identity.is_empty() {
                        tracing::info!("app {app_id} wants a web API ticket for {identity}");
                    }
                    let r = match steam::auth_ticket(&conn, &auth, app_id, pid).await {
                        Ok((ticket, crc, seq)) => Reply::Ticket { ticket, crc, seq },
                        Err(message) => Reply::Err { message },
                    };
                    let _ = reply.send(r);
                });
            }
            Request::AuthTicketWait { seq } => {
                let auth = self.auth.clone();
                tokio::spawn(async move {
                    let ok = steam::wait_ack(&auth, seq).await;
                    let _ = reply.send(if ok {
                        Reply::Ok
                    } else {
                        Reply::Err {
                            message: "Steam didn't confirm the ticket".into(),
                        }
                    });
                });
            }
            Request::CancelTicket { crc } => {
                steam::cancel_ticket(&conn, &self.auth, crc);
                let _ = reply.send(Reply::Ok);
            }
            Request::BeginAuth { steam_id, ticket } => {
                let auth = self.auth.clone();
                tokio::spawn(async move {
                    let (response, owner) =
                        steam::begin_auth(&conn, &auth, app_id, pid, steam_id, &ticket).await;
                    let _ = reply.send(Reply::AuthResult { response, owner });
                });
            }
            Request::EndAuth { steam_id } => {
                steam::end_auth(&conn, &self.auth, app_id, steam_id);
                let _ = reply.send(Reply::Ok);
            }
            Request::Poll => {
                let _ = reply.send(Reply::Events { events: Vec::new() });
            }
            Request::LobbyCreate { kind, max_members } => {
                let name = self.my_name();
                tokio::spawn(async move {
                    let (result, lobby) =
                        steam::lobby_create(&conn, app_id, kind, max_members, &name).await;
                    tracing::info!("app {app_id} created lobby {lobby}: result {result}");
                    if result == eresult::OK {
                        steam::lobby_refresh(&conn, app_id, lobby);
                    }
                    let _ = reply.send(Reply::LobbyCreated {
                        eresult: result,
                        lobby,
                    });
                });
            }
            Request::LobbyJoin { lobby } => {
                let name = self.my_name();
                tokio::spawn(async move {
                    let (response, lobby) = steam::lobby_join(&conn, app_id, lobby, &name).await;
                    let _ = reply.send(Reply::LobbyJoined { response, lobby });
                });
            }
            Request::LobbyLeave { lobby } => {
                steam::lobby_leave(&conn, app_id, lobby);
                let _ = reply.send(Reply::Ok);
            }
            Request::LobbyList { filters, count } => {
                tokio::spawn(async move {
                    let lobbies = steam::lobby_list(&conn, app_id, &filters, count).await;
                    let _ = reply.send(Reply::LobbyList { lobbies });
                });
            }
            Request::LobbySetData {
                lobby,
                member,
                data,
                max_members,
                kind,
                flags,
            } => {
                tokio::spawn(async move {
                    let result = steam::lobby_set_data(
                        &conn,
                        app_id,
                        me,
                        lobby,
                        member,
                        &data,
                        max_members,
                        kind,
                        flags,
                    )
                    .await;
                    let _ = reply.send(Reply::Result { eresult: result });
                });
            }
            Request::LobbyRefresh { lobby } => {
                steam::lobby_refresh(&conn, app_id, lobby);
                let _ = reply.send(Reply::Ok);
            }
            Request::LobbyChat { lobby, data } => {
                steam::lobby_chat(&conn, app_id, lobby, 0, &data);
                let _ = reply.send(Reply::Ok);
            }
            Request::LobbySetOwner { lobby, owner } => {
                steam::lobby_set_owner(&conn, app_id, lobby, owner);
                let _ = reply.send(Reply::Ok);
            }
            Request::LobbySetGameServer {
                lobby,
                ip,
                port,
                server,
            } => {
                steam::lobby_set_game_server(&conn, app_id, lobby, ip, port, server);
                let _ = reply.send(Reply::Ok);
            }
            Request::LobbyInvite { lobby, user } => {
                steam::lobby_invite(&conn, app_id, lobby, user);
                let _ = reply.send(Reply::Ok);
            }
            Request::Signal { to, data, lobby } => {
                steam::signal(&conn, app_id, me, to, &data, lobby);
                let _ = reply.send(Reply::Ok);
            }
            Request::LbFind {
                name,
                create,
                sort,
                display,
            } => {
                tokio::spawn(async move {
                    let _ = reply
                        .send(steam::lb_find(&conn, app_id, &name, create, sort, display).await);
                });
            }
            Request::LbEntries {
                lb,
                request,
                start,
                end,
                users,
            } => {
                tokio::spawn(async move {
                    let _ = reply.send(
                        steam::lb_entries(&conn, app_id, lb, request, start, end, &users).await,
                    );
                });
            }
            Request::LbUpload {
                lb,
                method,
                score,
                details,
            } => {
                tokio::spawn(async move {
                    let _ = reply
                        .send(steam::lb_upload(&conn, app_id, lb, method, score, &details).await);
                });
            }
            Request::GlobalPercentages => {
                tokio::spawn(async move {
                    let list = steam::global_percentages(&conn, app_id).await;
                    let _ = reply.send(Reply::Percentages { list });
                });
            }
            Request::Avatar { steam_id, size } => {
                let hash = self.avatar_hash(steam_id);
                tokio::spawn(async move {
                    let r = match steam::avatar(&hash, size).await {
                        Some((width, height, rgba)) => Reply::Image {
                            width,
                            height,
                            rgba,
                        },
                        None => Reply::Err {
                            message: "avatar unavailable".into(),
                        },
                    };
                    let _ = reply.send(r);
                });
            }
            Request::UgcQuery(q) => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::ugc::query(&conn, app_id, &q).await);
                });
            }
            Request::UgcSubscribed => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::ugc::subscribed(&conn, app_id, me).await);
                });
            }
            Request::UgcSubscribe { id, list, on } => {
                tokio::spawn(async move {
                    let _ = reply.send(Reply::Result {
                        eresult: crate::ugc::subscribe(&conn, app_id, id, list, on).await,
                    });
                });
            }
            Request::UgcVote { id, up } => {
                tokio::spawn(async move {
                    let _ = reply.send(Reply::Result {
                        eresult: crate::ugc::vote(&conn, id, up).await,
                    });
                });
            }
            Request::UgcGetVote { id } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::ugc::get_vote(&conn, id).await);
                });
            }
            Request::UgcDownload { id } => {
                let (dir, cell) = (self.game.install_dir.clone(), self.cell_id);
                tokio::spawn(async move {
                    let _ =
                        reply.send(crate::ugc::download(&conn, app_id, me, id, &dir, cell).await);
                });
            }
            Request::Inventory(op) => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::inventory::run(&conn, app_id, me, op).await);
                });
            }
            Request::ItemDefs => {
                let refresh = self.refresh_token.clone();
                tokio::spawn(async move {
                    // The web API answers for the digest when the game's own query can't.
                    let token = web_token(&conn, me, &refresh).await;
                    let _ = reply.send(crate::inventory::item_defs(&conn, app_id, token).await);
                });
            }
            Request::PromoItems => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::inventory::promo_items(&conn, app_id, me).await);
                });
            }
            Request::InputConfig => {
                let (root, dir) = (self.game.steam_root.clone(), self.game.install_dir.clone());
                tokio::spawn(async move {
                    let _ = reply
                        .send(crate::input_config::config(&conn, app_id, me, &root, &dir).await);
                });
            }
            Request::Overlay { dialog, target } => {
                // There's no overlay here: the game carries on as if it closed at once.
                tracing::info!(
                    "app {app_id} asked for the Steam overlay ({dialog}, {target}): none here"
                );
                let _ = reply.send(Reply::Ok);
            }
            Request::GameInvite { friend, connect } => {
                // Official clients drop invite markup from other clients; a
                // steam://run link arrives as a normal, clickable message.
                send_message(conn, friend, invite_link(app_id, &connect));
                let _ = reply.send(Reply::Ok);
            }
            Request::ServerList { filter, max } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::servers::list(&conn, app_id, &filter, max).await);
                });
            }
            Request::Http {
                method,
                url,
                headers,
                params,
                body,
                timeout_ms,
            } => {
                tokio::spawn(async move {
                    let _ = reply.send(
                        steam::http_request(method, &url, &headers, &params, body, timeout_ms)
                            .await,
                    );
                });
            }
            Request::EncryptedTicket { data } => {
                tokio::spawn(async move {
                    let r = match steam::encrypted_ticket(&conn, app_id, &data).await {
                        Ok(data) => Reply::Bytes { data },
                        Err(message) => Reply::Err { message },
                    };
                    let _ = reply.send(r);
                });
            }
            Request::OwnershipTicket { app_id: asked } => {
                let auth = self.auth.clone();
                tokio::spawn(async move {
                    let r = match steam::ownership_ticket(&conn, &auth, asked).await {
                        Ok(data) => {
                            offline::remember_ticket(me, asked, &data);
                            Reply::Bytes { data }
                        }
                        Err(message) => {
                            tracing::warn!("app {asked}: no ownership ticket: {message}");
                            Reply::Err { message }
                        }
                    };
                    let _ = reply.send(r);
                });
            }
            Request::LegacyKeys { apps } => {
                let allowed = self.key_apps(app_id);
                tokio::spawn(async move {
                    let keys = crate::legacy_keys::answer(&conn, me, &allowed, &apps).await;
                    let _ = reply.send(Reply::LegacyKeys { keys });
                });
            }
            Request::NetworkingCert { public_key } => {
                tokio::spawn(async move {
                    let _ = reply.send(steam::networking_cert(&conn, app_id, &public_key).await);
                });
            }
            Request::Rendezvous { to, data } => {
                steam::rendezvous(&conn, app_id, me, to, &data);
                let _ = reply.send(Reply::Ok);
            }
            Request::GsLogOn { .. }
            | Request::GsLogOff
            | Request::GsUpdate(_)
            | Request::GsBeginAuth { .. }
            | Request::GsEndAuth { .. }
            | Request::GsUserStats { .. }
            | Request::GsStoreStats { .. }
            | Request::GsNetworkingCert { .. }
            | Request::GsRendezvous { .. } => unreachable!("game server calls are routed above"),
            Request::TextInput { .. } | Request::TextInputClose { .. } => {
                unreachable!("answered above, without Steam")
            }
        }
    }

    /// Without Steam: the player and their stats from the cache, stats kept for later;
    /// anything that needs Steam fails the way it does in Steam's offline mode.
    fn answer_offline(&self, app_id: AppId, pid: u32, req: Request) -> Reply {
        let me = self.me;
        match req {
            Request::Hello => {
                tracing::info!(
                    "app {app_id} (pid {pid}) connected to steamcli's steamclient (offline)"
                );
                let mut session = self.session_for(app_id);
                session.stats = offline::offline_view(&offline::load_stats(me, app_id));
                Reply::Hello(Box::new(session))
            }
            Request::UserStats { steam_id } if steam_id == me => Reply::Stats {
                result: offline::offline_view(&offline::load_stats(me, app_id))
                    .ok_or_else(|| "offline".to_string()),
            },
            Request::UserStats { .. } => Reply::Stats {
                result: Err("offline".into()),
            },
            Request::StoreStats { stats, crc, reset } => {
                // Like Steam offline: kept here, sent once back online.
                offline::store_offline(me, app_id, &stats, reset);
                tracing::info!("app {app_id} stored {} stat(s) while offline", stats.len());
                Reply::Stored {
                    eresult: eresult::OK,
                    crc,
                }
            }
            Request::Poll => Reply::Events { events: Vec::new() },
            Request::RichPresence { .. }
            | Request::CancelTicket { .. }
            | Request::EndAuth { .. }
            | Request::LobbyLeave { .. }
            | Request::Overlay { .. } => Reply::Ok,
            Request::CurrentPlayers => Reply::Players { count: None },
            Request::GlobalPercentages => Reply::Percentages { list: Vec::new() },
            // Like Steam offline: the ticket it last gave, until it expires.
            Request::OwnershipTicket { app_id: asked } => match offline::ticket(me, asked) {
                Some(data) => Reply::Bytes { data },
                None => Reply::Err {
                    message: format!("no ownership ticket of app {asked} kept for offline"),
                },
            },
            // Like Steam offline: the keys it last gave.
            Request::LegacyKeys { apps } => Reply::LegacyKeys {
                keys: crate::legacy_keys::kept(me, &self.key_apps(app_id), &apps),
            },
            _ => Reply::Err {
                message: "not connected to Steam".into(),
            },
        }
    }

    /// The apps whose legacy CD keys a game may read: its own and its DLC's, as with Steam.
    fn key_apps(&self, app_id: AppId) -> Vec<AppId> {
        std::iter::once(app_id)
            .chain(self.dlc.iter().map(|d| d.0))
            .collect()
    }

    fn my_name(&self) -> String {
        Some(self.persona_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.account.clone())
    }

    fn avatar_hash(&self, steam_id: SteamId) -> String {
        self.personas
            .get(&steam_id)
            .and_then(|p| p.avatar_hash.clone())
            .unwrap_or_else(|| DEFAULT_AVATAR.into())
    }
}

fn is_game_server(req: &Request) -> bool {
    matches!(
        req,
        Request::GsLogOn { .. }
            | Request::GsLogOff
            | Request::GsUpdate(_)
            | Request::GsBeginAuth { .. }
            | Request::GsEndAuth { .. }
            | Request::GsUserStats { .. }
            | Request::GsStoreStats { .. }
            | Request::GsNetworkingCert { .. }
            | Request::GsRendezvous { .. }
    )
}

/// The app's installed depots as its install record (`appmanifest_<app>.acf`, `InstalledDepots`)
/// lists them, the game's own and its DLC's: (depot, DLC app or 0).
fn installed_depots(game: &Game, app_id: AppId) -> Vec<(u32, u32)> {
    steamcli_core::install::Library::new(&game.steam_root)
        .app_state(app_id)
        .ok()
        .flatten()
        .map(|s| {
            s.depots
                .iter()
                .map(|d| (d.depot, d.dlc_app.unwrap_or(0)))
                .collect()
        })
        .unwrap_or_default()
}

/// DLC left out of the install (Steam's `DisabledDLC`), which the game is told isn't installed.
fn disabled_dlc(game: &Game) -> Vec<AppId> {
    steamcli_core::install::Library::new(&game.steam_root)
        .app_state(game.app_id)
        .ok()
        .flatten()
        .map(|s| s.disabled_dlc)
        .unwrap_or_default()
}

/// The game's DLC the account owns, with names: `extended/listofdlc` of the game's app info,
/// then each owned one's `common/name`.
async fn owned_dlc(
    conn: &Connection,
    app_id: AppId,
    owned: &HashSet<AppId>,
) -> Vec<(AppId, String)> {
    let Some(info) = crate::pics::raw_app_info(conn, app_id).await else {
        return Vec::new();
    };
    let list = info
        .path(&["extended"])
        .and_then(|e| e.str("listofdlc"))
        .unwrap_or_default()
        .to_string();
    let ids: Vec<AppId> = list
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .filter(|id| owned.contains(id))
        .collect();
    let mut dlc: Vec<(AppId, String)> = stream::iter(ids)
        .map(|id| async move {
            let name = crate::pics::raw_app_info(conn, id)
                .await
                .and_then(|i| {
                    i.path(&["common"])
                        .and_then(|c| c.str("name"))
                        .map(String::from)
                })
                .unwrap_or_default();
            (id, name)
        })
        .buffer_unordered(DLC_IN_FLIGHT)
        .collect()
        .await;
    dlc.sort_unstable_by_key(|d| d.0);
    dlc
}

/// A web API access token from the saved login's refresh token, as Steam's client gets one.
/// The refresh token is not renewed, so the saved login stays as it is.
async fn web_token(conn: &Connection, me: SteamId, refresh_token: &str) -> Option<String> {
    if refresh_token.is_empty() {
        return None;
    }
    let req = CAuthenticationAccessTokenGenerateForAppRequest {
        refresh_token: Some(refresh_token.to_string()),
        steamid: Some(me),
        renewal_type: None,
    };
    match conn
        .call::<_, CAuthenticationAccessTokenGenerateForAppResponse>(
            "Authentication.GenerateAccessTokenForApp#1",
            &req,
        )
        .await
    {
        Ok(r) => Some(r.access_token().to_string()).filter(|t| !t.is_empty()),
        Err(e) => {
            tracing::warn!("no web access token: {e}");
            None
        }
    }
}

fn games_played(conn: &Connection, app: Option<AppId>) {
    let _ = conn.send(
        CLIENT_GAMES_PLAYED_WITH_DATA_BLOB,
        &CMsgClientGamesPlayed {
            games_played: app
                .map(|id| c_msg_client_games_played::GamePlayed {
                    game_id: Some(id as u64),
                    ..Default::default()
                })
                .into_iter()
                .collect(),
            client_os_type: Some(OS_TYPE_WIN11),
            ..Default::default()
        },
    );
}

fn send_message(conn: Connection, to: SteamId, text: String) {
    tokio::spawn(async move {
        let r: Result<CFriendMessagesSendMessageResponse, _> = conn
            .call(
                "FriendMessages.SendMessage#1",
                &CFriendMessagesSendMessageRequest {
                    steamid: Some(to),
                    chat_entry_type: Some(1),
                    message: Some(text),
                    contains_bbcode: Some(false),
                    ..Default::default()
                },
            )
            .await;
        if let Err(e) = r {
            tracing::warn!("game invite to {to} not sent: {e}");
        }
    });
}

/// Time played and stats kept while not connected: sent now that Steam is back.
async fn flush_offline(conn: &Connection, me: SteamId) {
    if !offline::SEND_TO_STEAM {
        return;
    }
    let unsent: Vec<offline::PlaySession> = offline::play_sessions(me)
        .into_iter()
        .filter(|s| !s.reported)
        .collect();
    if !unsent.is_empty() {
        // What Steam's own client sends for time played while disconnected.
        let req = CPlayerRecordDisconnectedPlaytimeRequest {
            play_sessions: unsent
                .iter()
                .map(
                    |s| c_player_record_disconnected_playtime_request::PlayHistory {
                        appid: Some(s.app_id),
                        session_time_start: Some(s.start as u32),
                        seconds: Some(s.seconds.min(u32::MAX as u64) as u32),
                        offline: Some(s.offline),
                        owner: Some(crate::account_id(me)),
                    },
                )
                .collect(),
        };
        match conn
            .call::<_, CPlayerRecordDisconnectedPlaytimeResponse>(
                "Player.RecordDisconnectedPlaytime#1",
                &req,
            )
            .await
        {
            Ok(_) => {
                tracing::info!("sent {} offline play session(s) to Steam", unsent.len());
                offline::mark_reported(me, &unsent);
            }
            Err(e) => tracing::warn!("offline play time not sent: {e}"),
        }
    }
    for app_id in offline::stats_pending(me) {
        send_offline_stats(conn, me, app_id).await;
    }
}

/// Send stats and achievements a game stored while offline.
async fn send_offline_stats(conn: &Connection, me: SteamId, app_id: AppId) {
    let pending = offline::load_stats(me, app_id);
    if pending.pending.is_empty() && !pending.reset {
        return;
    }
    let current = match steam::user_stats(conn, app_id, me, "english").await {
        Ok(s) => s,
        Err(e) => return tracing::warn!("offline stats of {app_id} not sent: {e}"),
    };
    let values: Vec<(u32, u32)> = pending
        .pending
        .iter()
        .map(
            |(&id, &v)| match current.stats.iter().find(|s| s.id == id) {
                // Achievements unlocked elsewhere in the meantime stay unlocked.
                Some(s) if s.kind == 4 && !pending.reset => (id, v | s.value),
                _ => (id, v),
            },
        )
        .collect();
    let (result, _) =
        steam::store_stats(conn, app_id, me, &values, current.crc, pending.reset).await;
    if result == eresult::OK {
        tracing::info!(
            "sent {} stat(s) of {app_id} stored while offline",
            values.len()
        );
        offline::stats_sent(me, app_id);
        if let Ok(fresh) = steam::user_stats(conn, app_id, me, "english").await {
            offline::remember_stats(me, app_id, &fresh);
        }
    } else {
        tracing::warn!("Steam didn't take the offline stats of {app_id}: result {result}");
    }
}

/// `steam://run/<app>//<connect>`: how Steam's client sends a game invite as plain text.
fn invite_link(app_id: AppId, connect: &str) -> String {
    let args: String = connect
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~+".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!("steam://run/{app_id}//{args}")
}

fn is_individual(id: SteamId) -> bool {
    (id >> 52) & 0xF == 1
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The session's next message; never, without one.
async fn next_message(session: &mut Option<Session>) -> Option<Packet> {
    match session {
        Some(s) => s.next_message().await,
        None => std::future::pending().await,
    }
}

/// Wait until `at`; forever when `None`.
async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// Make this process the child subreaper of what it starts from now on: a process of the game
/// left behind by its parent comes to us, and [`Host::run`] waits for it. False when the kernel
/// refuses. Call before starting the game.
pub fn adopt_orphans() -> bool {
    // SAFETY: prctl(2) with integer arguments only.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) == 0 }
}

/// Reap children until there are none: the game's processes left to us by [`adopt_orphans`].
/// Only after the program tokio waits for has ended, so its status isn't taken from it.
fn wait_orphans() {
    loop {
        let mut status = 0;
        // SAFETY: waitpid(2) writes the status into a local.
        let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
        if pid < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return; // ECHILD: none left
        }
    }
}

/// Our children's pids (the game's program, and what it left to us), from /proc.
fn children() -> Vec<i32> {
    let me = std::process::id().to_string();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.filter_map(|e| {
        let name = e.ok()?.file_name().into_string().ok()?;
        let pid: i32 = name.parse().ok()?;
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The parent is the second field after the parenthesised name.
        let ppid = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?;
        (ppid == me).then_some(pid)
    })
    .collect()
}

/// Pass a signal to the game's program and to every process of it we adopted.
fn forward(child: &tokio::process::Child, sig: i32) {
    let mut pids = children();
    if let Some(pid) = child.id() {
        pids.push(pid as i32);
    }
    pids.sort_unstable();
    pids.dedup();
    for pid in pids {
        // SAFETY: kill(2) on our own children; no memory is involved.
        unsafe {
            libc::kill(pid, sig);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The offline cache's folder is set once per process: one for all these tests, which
    /// keep apart by using different Steam ids.
    fn root() -> &'static Path {
        static ROOT: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        ROOT.get_or_init(|| tempfile::tempdir().unwrap()).path()
    }

    fn host(me: SteamId) -> Host {
        let game = Game {
            app_id: 480,
            install_dir: root().join("steamapps/common/Spacewar"),
            steam_root: root().into(),
        };
        Host::new(game, me, "player", root(), root()).unwrap().0
    }

    #[test]
    fn invite_link_escapes_the_connect_line() {
        assert_eq!(
            invite_link(480, "+connect 1.2.3.4:27015"),
            "steam://run/480//+connect%201.2.3.4%3A27015"
        );
    }

    #[test]
    fn only_people_are_individuals() {
        assert!(is_individual(76561197960287930));
        // A group (clan) id.
        assert!(!is_individual(103582791429521408));
    }

    #[tokio::test]
    async fn offline_start_answers_from_the_cache() {
        let me = 76561197960287930;
        let host = host(me);
        let Reply::Hello(s) = host.answer_offline(480, 1, Request::Hello) else {
            panic!("no hello")
        };
        assert!(s.offline);
        assert_eq!(
            (s.steam_id, s.persona_name.as_str(), s.owned.as_slice()),
            (me, "player", &[480][..])
        );
        // Stats stored offline are kept for later.
        let r = host.answer_offline(
            480,
            1,
            Request::StoreStats {
                stats: vec![(7, 1)],
                crc: 3,
                reset: false,
            },
        );
        assert!(matches!(r, Reply::Stored { eresult: 1, crc: 3 }));
        assert_eq!(offline::stats_pending(me), vec![480]);
        // What needs Steam fails.
        assert!(matches!(
            host.answer_offline(
                480,
                1,
                Request::LobbyCreate {
                    kind: 0,
                    max_members: 4
                }
            ),
            Reply::Err { .. }
        ));
    }

    #[tokio::test]
    async fn session_lists_the_installed_depots() {
        use steamcli_core::install::{AppState, InstalledDepot, Library, acf};
        let lib = tempfile::tempdir().unwrap();
        let game = Game {
            app_id: 480,
            install_dir: lib.path().join("steamapps/common/Spacewar"),
            steam_root: lib.path().into(),
        };
        let (h, _calls) = Host::new(game, 76561197960287934, "player", root(), root()).unwrap();
        // Nothing installed: none.
        assert!(h.session_for(480).depots.is_empty());
        let depot = |depot, dlc_app| InstalledDepot {
            depot,
            manifest: 7,
            size: 1,
            dlc_app,
        };
        let state = AppState {
            app_id: 480,
            name: "Spacewar".into(),
            install_dir: "Spacewar".into(),
            build_id: 1,
            size_on_disk: 3,
            last_updated: 0,
            depots: vec![depot(481, None), depot(482, None), depot(491, Some(490))],
            branch: "public".into(),
            language: "english".into(),
            os: "windows".into(),
            complete: true,
            disabled_dlc: Vec::new(),
            shared_depots: Vec::new(),
            install_scripts: Vec::new(),
        };
        let library = Library::new(lib.path());
        std::fs::create_dir_all(library.steamapps()).unwrap();
        acf::write(&library.app_manifest(480), &state, 1).unwrap();
        assert_eq!(
            h.session_for(480).depots,
            vec![(481, 0), (482, 0), (491, 490)]
        );
    }

    #[tokio::test]
    async fn snapshot_carries_the_account_to_an_offline_start() {
        let me = 76561197960287935;
        offline::set_root(root());
        let snap = protocol::Session {
            persona_name: "Gordon".into(),
            country: "BE".into(),
            owned: vec![480, 481],
            dlc: vec![(481, "Extra".into())],
            stats: Some(Default::default()),
            ..Default::default()
        };
        offline::save_snapshot(me, 480, &snap);
        assert!(offline::load_snapshot(me, 480).unwrap().stats.is_none());
        let s = host(me).session_for(480);
        assert_eq!(
            (s.persona_name.as_str(), s.country.as_str()),
            ("Gordon", "BE")
        );
        assert_eq!(s.owned, vec![480, 481]);
        assert_eq!(s.dlc, vec![(481, "Extra".to_string())]);
    }
}
