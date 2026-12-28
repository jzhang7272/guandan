//! The per-connection WebSocket task (TECH_SPEC.md §5): upgrade, assign a
//! `ConnectionId`, send `RoomEvent::Connected`, then one `tokio::select!` loop
//! between the socket, the Room's outgoing channel and a keepalive timer
//! (CONNECTION_SPEC.md §5).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};

use super::protocol::{ClientMessage, ServerMessage};
use super::registry::{Registry, RoomCode};
use super::room::{ConnectionId, RoomEvent};

/// Source of `ConnectionId`s: each number is handed out once per process.
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(0);

/// How often the server pings a connection, and how long it waits without
/// hearing anything before closing it (CONNECTION_SPEC.md §2, §5).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Keepalive {
    /// A WebSocket Ping frame this often. Well under Cloudflare's ~100 s
    /// idle limit; browsers answer with a Pong automatically.
    pub every: Duration,
    /// Nothing at all received for this long → the connection is dead
    /// (three missed keepalives).
    pub silence_limit: Duration,
}

pub(crate) const KEEPALIVE: Keepalive = Keepalive {
    every: Duration::from_secs(30),
    silence_limit: Duration::from_secs(90),
};

/// `GET /{code}/ws`: accept the upgrade into that room and run the
/// connection in its own task. An unknown code is a 404 (checked first, so a
/// plain GET for a closed room gets a 404 too).
pub async fn upgrade(
    Path(code): Path<String>,
    State(registry): State<Arc<Registry>>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    upgrade_with(&code, &registry, ws, KEEPALIVE)
}

/// `upgrade` with the keepalive timings as a parameter (tests use short ones).
fn upgrade_with(
    code: &str,
    registry: &Registry,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    keepalive: Keepalive,
) -> Response {
    let Some(events) = RoomCode::parse(code).and_then(|code| registry.get(&code)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match ws {
        Ok(ws) => ws.on_upgrade(move |socket| run_connection(socket, events, keepalive)),
        // Not a WebSocket request.
        Err(rejection) => rejection.into_response(),
    }
}

/// Runs one connection until either the browser or the Room goes away.
///
/// A single `select!` loop owns the socket, so there is no `socket.split()`
/// and no second task: whichever branch fires uses the socket in its body.
async fn run_connection(
    mut socket: WebSocket,
    events: mpsc::UnboundedSender<RoomEvent>,
    keepalive: Keepalive,
) {
    // Relaxed is enough: we only need uniqueness, not ordering with other memory.
    let id = ConnectionId(NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed));
    // Unbounded so the Room never waits on a slow browser (§5).
    let (outgoing, mut from_room) = mpsc::unbounded_channel::<ServerMessage>();
    tracing::info!(id = id.0, "connection opened");

    if events.send(RoomEvent::Connected { id, outgoing }).is_err() {
        // The room closed between the lookup and now; nothing to serve.
        return;
    }

    // The first tick of an interval fires at once; start one period from now.
    let mut keepalive_timer =
        tokio::time::interval_at(Instant::now() + keepalive.every, keepalive.every);
    keepalive_timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Any frame from the browser (text, Pong, …) proves it's still there.
    let mut last_heard = Instant::now();

    loop {
        tokio::select! {
            frame = socket.recv() => {
                if matches!(frame, Some(Ok(_))) {
                    last_heard = Instant::now();
                }
                match frame {
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str::<ClientMessage>(&text) {
                        // Heartbeat: answered here, never sent to the Room.
                        Ok(ClientMessage::Ping) => {
                            if !send_message(&mut socket, id, &ServerMessage::Pong).await {
                                break;
                            }
                        }
                        Ok(message) => {
                            if events.send(RoomEvent::Message { id, message }).is_err() {
                                break;
                            }
                        }
                        // A malformed frame is a client bug, not a reason to
                        // drop the connection.
                        Err(err) => tracing::warn!(id = id.0, %err, "dropping unparsable frame"),
                    }
                }
                // The browser closed the socket, or the connection broke.
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                // Binary / ping / pong: not part of the protocol (axum
                // answers pings by itself). They still count as "heard".
                Some(Ok(_)) => {}
                }
            },
            message = from_room.recv() => match message {
                Some(message) => {
                    if !send_message(&mut socket, id, &message).await {
                        break;
                    }
                }
                // The Room dropped our sender (after `Kicked`, or because the
                // room closed). Send a Close frame so the browser sees a clean
                // close, not a drop.
                None => {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
            },
            _ = keepalive_timer.tick() => {
                // A browser that has gone quiet this long is gone (a phone
                // in the background, a dropped network): close, so the seat
                // shows offline instead of silently hanging on.
                if last_heard.elapsed() >= keepalive.silence_limit {
                    tracing::info!(id = id.0, "connection silent, closing");
                    break;
                }
                if socket.send(Message::Ping(Default::default())).await.is_err() {
                    break;
                }
            }
        }
    }

    tracing::info!(id = id.0, "connection closed");
    // If the Room is gone there is nobody left to tell, so ignore the error.
    let _ = events.send(RoomEvent::Disconnected { id });
}

/// Serializes `message` and sends it as a text frame. False if the socket
/// is gone (the caller ends the connection). A message that fails to
/// serialize is logged and skipped.
async fn send_message(socket: &mut WebSocket, id: ConnectionId, message: &ServerMessage) -> bool {
    let json = match serde_json::to_string(message) {
        Ok(json) => json,
        Err(err) => {
            tracing::error!(id = id.0, %err, "failed to serialize a message");
            return true;
        }
    };
    socket.send(Message::Text(json.into())).await.is_ok()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use rand::SeedableRng;
    use rand::rngs::StdRng;
    use tokio_tungstenite::tungstenite;

    use super::*;
    use crate::server::registry::MAX_ROOMS;
    use crate::server::room::RoomTimings;

    /// The one end-to-end smoke test (TECH_SPEC.md §8): a real server on an
    /// ephemeral port and a real WebSocket client; `POST /api/rooms`, then
    /// `Join` on `/{code}/ws` → `Joined` + `State`. It proves the plumbing
    /// only; Room behavior is tested in `room.rs`.
    #[tokio::test]
    async fn join_over_a_real_websocket() {
        let timings = RoomTimings {
            abandon_after: Duration::from_secs(60),
            idle_close_after: Duration::from_secs(60),
        };
        let registry = Arc::new(Registry::new(StdRng::seed_from_u64(7), timings, MAX_ROOMS));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = crate::server::router(registry);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let code = create_room(addr).await;
        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/{code}/ws"))
            .await
            .unwrap();
        let join = ClientMessage::Join {
            display_name: "Josey".to_string(),
            reconnect_token: None,
        };
        let join = serde_json::to_string(&join).unwrap();
        client.send(tungstenite::Message::text(join)).await.unwrap();

        let joined = next_message(&mut client).await;
        assert!(matches!(joined, ServerMessage::Joined { .. }), "{joined:?}");
        let state = next_message(&mut client).await;
        assert!(matches!(state, ServerMessage::State(_)), "{state:?}");

        // An unknown code refuses the upgrade with a 404.
        assert_ne!(code, "482193");
        let unknown = tokio_tungstenite::connect_async(format!("ws://{addr}/482193/ws")).await;
        match unknown {
            Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 404),
            other => panic!("expected a 404, got {other:?}"),
        }
    }

    /// When a room closes, its sockets get a Close frame (the contract the
    /// client's "This game has ended" relies on, LOBBY_FLOW_SPEC.md §5.3).
    #[tokio::test]
    async fn a_closing_room_closes_its_sockets() {
        let timings = RoomTimings {
            abandon_after: Duration::from_secs(60),
            idle_close_after: Duration::from_millis(200),
        };
        let registry = Arc::new(Registry::new(StdRng::seed_from_u64(7), timings, MAX_ROOMS));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = crate::server::router(Arc::clone(&registry));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let code = create_room(addr).await;
        // Connected but never joined, so the idle timer keeps running.
        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/{code}/ws"))
            .await
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .expect("timed out waiting for the room to close");
        assert!(
            matches!(frame, Some(Ok(tungstenite::Message::Close(_))) | None),
            "{frame:?}"
        );
        let code = RoomCode::parse(&code).unwrap();
        assert!(registry.get(&code).is_none());
    }

    /// A real server with the normal routes, plus `/{code}/ws-fast`: the same
    /// WebSocket with short keepalive timings (CONNECTION_SPEC.md §6).
    async fn serve_with_fast_keepalive(registry: Arc<Registry>) -> std::net::SocketAddr {
        use axum::routing::get;
        const FAST: Keepalive = Keepalive {
            every: Duration::from_millis(100),
            silence_limit: Duration::from_millis(300),
        };
        let fast = axum::Router::new()
            .route(
                "/{code}/ws-fast",
                get(
                    |Path(code): Path<String>,
                     State(registry): State<Arc<Registry>>,
                     ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>| async move {
                        upgrade_with(&code, &registry, ws, FAST)
                    },
                ),
            )
            .with_state(Arc::clone(&registry));
        let app = crate::server::router(registry).merge(fast);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    fn test_registry() -> Arc<Registry> {
        let timings = RoomTimings {
            abandon_after: Duration::from_secs(60),
            idle_close_after: Duration::from_secs(60),
        };
        Arc::new(Registry::new(StdRng::seed_from_u64(7), timings, MAX_ROOMS))
    }

    fn text(message: &ClientMessage) -> tungstenite::Message {
        tungstenite::Message::text(serde_json::to_string(message).unwrap())
    }

    fn join(name: &str) -> ClientMessage {
        ClientMessage::Join {
            display_name: name.to_string(),
            reconnect_token: None,
        }
    }

    /// `Ping` gets exactly one `Pong`, before and after joining, and never
    /// reaches the Room (no State broadcast because of it).
    #[tokio::test]
    async fn ping_is_answered_with_pong() {
        let addr = serve_with_fast_keepalive(test_registry()).await;
        let code = create_room(addr).await;
        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/{code}/ws"))
            .await
            .unwrap();

        // Not joined yet: still a Pong (not Rejected NotJoined).
        client.send(text(&ClientMessage::Ping)).await.unwrap();
        assert_eq!(next_message(&mut client).await, ServerMessage::Pong);

        client.send(text(&join("Josey"))).await.unwrap();
        assert!(matches!(
            next_message(&mut client).await,
            ServerMessage::Joined { .. }
        ));
        assert!(matches!(
            next_message(&mut client).await,
            ServerMessage::State(_)
        ));

        client.send(text(&ClientMessage::Ping)).await.unwrap();
        assert_eq!(next_message(&mut client).await, ServerMessage::Pong);
        // Nothing else follows (the Room never saw the Ping).
        let extra = tokio::time::timeout(Duration::from_millis(200), client.next()).await;
        assert!(extra.is_err(), "unexpected frame after Pong: {extra:?}");
    }

    /// A quiet connection gets WebSocket Ping frames, and a client that
    /// answers them (tungstenite pongs while it reads) stays connected well
    /// past the silence limit.
    #[tokio::test]
    async fn keepalive_pings_keep_a_quiet_connection_open() {
        let addr = serve_with_fast_keepalive(test_registry()).await;
        let code = create_room(addr).await;
        let (mut client, _) =
            tokio_tungstenite::connect_async(format!("ws://{addr}/{code}/ws-fast"))
                .await
                .unwrap();

        let mut pings = 0;
        let until = tokio::time::Instant::now() + Duration::from_millis(1000);
        while let Ok(frame) = tokio::time::timeout_at(until, client.next()).await {
            match frame {
                Some(Ok(tungstenite::Message::Ping(_))) => pings += 1,
                other => panic!("connection should stay open, got {other:?}"),
            }
        }
        assert!(pings >= 5, "expected a Ping every 100ms, got {pings}");
    }

    /// A client that goes silent (never reads, so never answers the
    /// keepalive) is closed after the silence limit, and the Room treats it
    /// as a disconnect: the other player sees the seat go offline.
    #[tokio::test]
    async fn a_silent_connection_is_closed_and_shown_offline() {
        let addr = serve_with_fast_keepalive(test_registry()).await;
        let code = create_room(addr).await;
        let url = format!("ws://{addr}/{code}/ws-fast");

        let (mut silent, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        silent.send(text(&join("Josey"))).await.unwrap();
        // Josey's Joined + State arrive but are never read: no Pongs go back.

        let (mut watcher, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        watcher.send(text(&join("Alex"))).await.unwrap();

        // Alex keeps reading (and so answering Pings) until a State shows
        // Josey's seat without a live connection.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut seen_online = false;
        loop {
            let frame = tokio::time::timeout_at(deadline, watcher.next())
                .await
                .expect("Josey was never shown offline");
            let Some(Ok(tungstenite::Message::Text(json))) = frame else {
                continue;
            };
            if let ServerMessage::State(state) = serde_json::from_str(&json).unwrap() {
                let josey = state
                    .seats
                    .iter()
                    .find(|s| s.display_name.as_deref() == Some("Josey"));
                // Seen online at least once, then gone (an unlocked lobby
                // frees the seat) or offline.
                match josey {
                    Some(seat) if seat.connected => seen_online = true,
                    _ if seen_online => break,
                    _ => {}
                }
            }
        }
        drop(silent);
    }

    /// `POST /api/rooms` over a bare TCP socket; returns the new code.
    async fn create_room(addr: std::net::SocketAddr) -> String {
        use std::io::{Read, Write};
        let request = format!(
            "POST /api/rooms HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let response = tokio::task::spawn_blocking(move || {
            let mut stream = std::net::TcpStream::connect(addr).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        })
        .await
        .unwrap();
        assert!(response.starts_with("HTTP/1.1 201"), "{response}");
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        body["code"].as_str().unwrap().to_string()
    }

    /// The next server message, with a timeout so a broken server fails the
    /// test instead of hanging it.
    async fn next_message<S>(client: &mut S) -> ServerMessage
    where
        S: StreamExt<Item = Result<tungstenite::Message, tungstenite::Error>> + Unpin,
    {
        let frame = tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .expect("timed out waiting for the server")
            .expect("the server closed the socket")
            .unwrap();
        serde_json::from_str(frame.to_text().unwrap()).unwrap()
    }
}
