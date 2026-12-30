//! Session state machine for the AF_XDP scaffold.
//!
//! States: NEW -> HANDSHAKE -> READY -> BUSY -> CLOSING -> CLOSED.
//!
//! The machine enforces negotiated limits, an in-flight window, bounded
//! idempotency dedup, and clock-driven timeouts. It is a pure state/model: the
//! caller performs application/backend work between `accept` and `complete`.
//! A request timeout is reported explicitly and frees the in-flight slot; it
//! does not assert that the operation did or did not happen. Non-idempotent
//! retries remain an application/contract decision.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::afxd::clock::Clock;
use crate::afxd::error::{constant_time_eq, Error};
use crate::afxd::idempotency::IdempotencyStore;
use crate::afxd::message::{IncomingMessage, RequestId, Response};
use crate::afxd::metrics::Metrics;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    New,
    Handshake,
    Ready,
    Busy,
    Closing,
    Closed,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "NEW",
            Self::Handshake => "HANDSHAKE",
            Self::Ready => "READY",
            Self::Busy => "BUSY",
            Self::Closing => "CLOSING",
            Self::Closed => "CLOSED",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    HandshakeTimeout,
    IdleTimeout,
    ClosingCompleted,
    Shutdown,
    ProtocolError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionConfig {
    pub protocol_version: u32,
    pub max_frame_bytes: usize,
    pub max_message_bytes: usize,
    pub max_chunks: u32,
    pub max_inflight: usize,
    pub dedup_capacity: usize,
    pub handshake_timeout: Duration,
    pub idle_timeout: Duration,
    pub request_timeout: Duration,
}

impl SessionConfig {
    /// Construct a config from explicit policy fields. The argument count is
    /// deliberate (protocol/frame/message/chunks/inflight/dedup/timeouts); a
    /// builder would obscure which value is which at call sites.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        protocol_version: u32,
        max_frame_bytes: usize,
        max_message_bytes: usize,
        max_chunks: u32,
        max_inflight: usize,
        dedup_capacity: usize,
        handshake_timeout: Duration,
        idle_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, Error> {
        let config = Self {
            protocol_version,
            max_frame_bytes,
            max_message_bytes,
            max_chunks,
            max_inflight,
            dedup_capacity,
            handshake_timeout,
            idle_timeout,
            request_timeout,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn defaults() -> Self {
        Self::new(
            1,
            64 * 1024,
            1024 * 1024,
            256,
            64,
            256,
            Duration::from_secs(5),
            Duration::from_secs(30),
            Duration::from_secs(10),
        )
        .expect("default session config is valid")
    }

    fn validate(&self) -> Result<(), Error> {
        if self.protocol_version == 0 {
            return Err(Error::InvalidRequest(
                "protocol_version must be greater than zero",
            ));
        }
        if self.max_frame_bytes == 0 {
            return Err(Error::InvalidRequest(
                "max_frame_bytes must be greater than zero",
            ));
        }
        if self.max_message_bytes < self.max_frame_bytes {
            return Err(Error::InvalidRequest(
                "max_message_bytes must be greater than or equal to max_frame_bytes",
            ));
        }
        if self.max_chunks == 0 {
            return Err(Error::InvalidRequest(
                "max_chunks must be greater than zero",
            ));
        }
        if self.max_inflight == 0 {
            return Err(Error::InvalidRequest(
                "max_inflight must be greater than zero",
            ));
        }
        if self.dedup_capacity == 0 {
            return Err(Error::InvalidRequest(
                "dedup_capacity must be greater than zero",
            ));
        }
        if self.handshake_timeout.is_zero()
            || self.idle_timeout.is_zero()
            || self.request_timeout.is_zero()
        {
            return Err(Error::InvalidRequest(
                "session timeouts must be greater than zero",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq)]
pub struct Hello {
    pub api_version: u32,
    pub max_frame_bytes: usize,
    pub max_message_bytes: usize,
    pub max_chunks: u32,
    pub max_inflight: usize,
    pub token: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Negotiation {
    pub protocol_version: u32,
    pub max_frame_bytes: usize,
    pub max_message_bytes: usize,
    pub max_chunks: u32,
    pub max_inflight: usize,
}

#[derive(Debug)]
pub enum Accepted {
    Request {
        deadline: Instant,
        idempotency_key: Option<String>,
    },
    Notification,
    Duplicate(Response),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    Closed { reason: CloseReason },
    RequestExpired { id: RequestId },
}

struct Inflight {
    deadline: Instant,
    idempotency_key: Option<String>,
}

/// A single application session. The caller supplies a clock and drives
/// `poll_timeouts` from its event loop; the session does not spawn threads or
/// perform I/O.
pub struct Session<C: Clock> {
    session_id: u64,
    config: SessionConfig,
    clock: C,
    state: State,
    expected_token: Option<String>,
    negotiated: Option<Negotiation>,
    inflight: HashMap<RequestId, Inflight>,
    dedup: IdempotencyStore<Response>,
    last_activity: Instant,
    handshake_deadline: Instant,
    metrics: Metrics,
}

impl<C: Clock> Session<C> {
    pub fn new(session_id: u64, config: SessionConfig, clock: C) -> Self {
        Self::try_new(session_id, config, clock).expect("session config must be valid")
    }

    pub fn try_new(session_id: u64, config: SessionConfig, clock: C) -> Result<Self, Error> {
        config.validate()?;
        let now = clock.now();
        let metrics = Metrics {
            sessions_started: 1,
            ..Metrics::default()
        };
        Ok(Self {
            session_id,
            config,
            clock,
            state: State::New,
            expected_token: None,
            negotiated: None,
            inflight: HashMap::new(),
            dedup: IdempotencyStore::new(config.dedup_capacity),
            last_activity: now,
            handshake_deadline: now + config.handshake_timeout,
            metrics,
        })
    }

    /// Bind the expected handshake token. `None` means no token is required.
    /// The token is not logged and is not part of this struct's public fields.
    pub fn with_auth_token(mut self, token: Option<String>) -> Self {
        self.expected_token = token;
        self
    }

    pub fn id(&self) -> u64 {
        self.session_id
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn negotiation(&self) -> Option<Negotiation> {
        self.negotiated
    }

    pub fn inflight_len(&self) -> usize {
        self.inflight.len()
    }

    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    #[cfg(test)]
    fn dedup_len_for_test(&self) -> usize {
        self.dedup.len()
    }

    pub fn handshake(&mut self, hello: Hello) -> Result<Negotiation, Error> {
        if self.state != State::New {
            return Err(Error::InvalidRequest("handshake requires the NEW state"));
        }
        let now = self.clock.now();
        if now >= self.handshake_deadline {
            self.close_internal(CloseReason::HandshakeTimeout);
            return Err(Error::HandshakeFailed("handshake timeout"));
        }
        if hello.api_version != self.config.protocol_version {
            self.metrics.handshake_failures += 1;
            self.close_internal(CloseReason::ProtocolError);
            return Err(Error::HandshakeFailed("api_version mismatch"));
        }

        let authenticated = match (&self.expected_token, &hello.token) {
            (None, _) => true,
            (Some(expected), Some(given)) => {
                constant_time_eq(expected.as_bytes(), given.as_bytes())
            }
            (Some(_), None) => false,
        };
        if !authenticated {
            self.metrics.handshake_failures += 1;
            self.close_internal(CloseReason::ProtocolError);
            return Err(Error::AuthFailed);
        }

        let max_frame_bytes = hello.max_frame_bytes.min(self.config.max_frame_bytes);
        let max_message_bytes = hello.max_message_bytes.min(self.config.max_message_bytes);
        let max_chunks = hello.max_chunks.min(self.config.max_chunks);
        let max_inflight = hello.max_inflight.min(self.config.max_inflight);
        if max_frame_bytes == 0 || max_message_bytes == 0 || max_chunks == 0 || max_inflight == 0 {
            return Err(Error::LimitNegotiationFailed(
                "negotiated limit must be greater than zero",
            ));
        }
        if max_message_bytes < max_frame_bytes {
            return Err(Error::LimitNegotiationFailed(
                "negotiated max_message_bytes must be greater than or equal to max_frame_bytes",
            ));
        }

        let negotiation = Negotiation {
            protocol_version: self.config.protocol_version,
            max_frame_bytes,
            max_message_bytes,
            max_chunks,
            max_inflight,
        };
        self.negotiated = Some(negotiation);
        self.state = State::Handshake;
        self.last_activity = now;
        // Reach READY within the same handshake call; the intermediate state is
        // not observable after a successful handshake.
        self.state = State::Ready;
        Ok(negotiation)
    }

    /// Accept a request or notification. Requests reserve an in-flight slot and
    /// a deadline; duplicates with a completed idempotency key return the cached
    /// response without consuming a slot.
    pub fn accept(&mut self, message: IncomingMessage) -> Result<Accepted, Error> {
        let now = self.clock.now();
        match self.state {
            State::Closed => return Err(Error::SessionClosed),
            State::Closing => match message {
                IncomingMessage::Notification(_) => {
                    self.metrics.notifications_received += 1;
                    self.last_activity = now;
                    return Ok(Accepted::Notification);
                }
                IncomingMessage::Request(_) => return Err(Error::Closing),
            },
            State::Ready | State::Busy => {}
            State::New | State::Handshake => return Err(Error::NotReady),
        }

        match message {
            IncomingMessage::Notification(notification) => {
                if notification.idempotency_key.is_some() {
                    return Err(Error::InvalidNotification);
                }
                self.metrics.notifications_received += 1;
                self.last_activity = now;
                Ok(Accepted::Notification)
            }
            IncomingMessage::Request(request) => {
                let negotiation = self.negotiated.ok_or(Error::NotReady)?;

                if self.inflight.len() >= negotiation.max_inflight {
                    self.metrics.requests_failed += 1;
                    return Err(Error::Overloaded {
                        limit: negotiation.max_inflight,
                    });
                }

                if let Some(key) = request.idempotency_key.as_deref() {
                    if let Some(cached) = self.dedup.get(key) {
                        let mut response = cached.clone();
                        // A retry is answered for the retry's id, with the
                        // original result/error.
                        response.id = request.id.clone();
                        self.metrics.duplicates_served += 1;
                        self.last_activity = now;
                        return Ok(Accepted::Duplicate(response));
                    }
                    if self
                        .inflight
                        .values()
                        .any(|entry| entry.idempotency_key.as_deref() == Some(key))
                    {
                        self.metrics.duplicates_in_flight += 1;
                        return Err(Error::DuplicateInFlight);
                    }
                }

                let deadline = now + self.config.request_timeout;
                self.inflight.insert(
                    request.id.clone(),
                    Inflight {
                        deadline,
                        idempotency_key: request.idempotency_key.clone(),
                    },
                );
                self.metrics.requests_started += 1;
                self.metrics.note_inflight_peak(self.inflight.len());
                if self.state == State::Ready {
                    self.state = State::Busy;
                }
                self.last_activity = now;
                Ok(Accepted::Request {
                    deadline,
                    idempotency_key: request.idempotency_key,
                })
            }
        }
    }

    /// Complete an accepted request with its response. The response id must
    /// match; completing an idempotency-keyed request stores the response in
    /// the bounded dedup window.
    pub fn complete(&mut self, id: &RequestId, response: Response) -> Result<(), Error> {
        if response.id != *id {
            return Err(Error::IdMismatch);
        }
        let now = self.clock.now();
        let entry = self.inflight.remove(id).ok_or(Error::UnknownRequest)?;

        if let Some(key) = entry.idempotency_key.as_deref() {
            let before = self.dedup.evictions();
            self.dedup.insert(key.to_owned(), response.clone());
            self.metrics.dedup_evictions += self.dedup.evictions() - before;
        }

        self.metrics.requests_completed += 1;
        if self.inflight.is_empty() {
            match self.state {
                State::Busy => self.state = State::Ready,
                State::Closing => self.close_internal(CloseReason::ClosingCompleted),
                _ => {}
            }
        }
        self.last_activity = now;
        Ok(())
    }

    /// Request close. With no in-flight work this becomes CLOSING and the next
    /// poll closes; with work it stays CLOSING until they complete (or their
    /// request deadlines expire).
    pub fn begin_close(&mut self) -> Result<(), Error> {
        match self.state {
            State::Closed => Err(Error::SessionClosed),
            State::New | State::Handshake => {
                self.close_internal(CloseReason::Shutdown);
                Ok(())
            }
            State::Ready | State::Busy | State::Closing => {
                self.state = State::Closing;
                Ok(())
            }
        }
    }

    /// Advance deadline checks using the session clock. Returns close/expiration
    /// events. Call this from the owner's poll loop; the session never sleeps.
    pub fn poll_timeouts(&mut self) -> Vec<SessionEvent> {
        let now = self.clock.now();
        let mut events = Vec::new();

        match self.state {
            State::Closed => return events,
            State::New | State::Handshake => {
                if now >= self.handshake_deadline {
                    self.close_internal(CloseReason::HandshakeTimeout);
                    events.push(SessionEvent::Closed {
                        reason: CloseReason::HandshakeTimeout,
                    });
                    return events;
                }
            }
            State::Closing => {
                if self.inflight.is_empty() {
                    self.close_internal(CloseReason::ClosingCompleted);
                    events.push(SessionEvent::Closed {
                        reason: CloseReason::ClosingCompleted,
                    });
                    return events;
                }
            }
            State::Ready | State::Busy => {
                if now.saturating_duration_since(self.last_activity) >= self.config.idle_timeout {
                    self.close_internal(CloseReason::IdleTimeout);
                    events.push(SessionEvent::Closed {
                        reason: CloseReason::IdleTimeout,
                    });
                    return events;
                }
            }
        }

        let expired: Vec<RequestId> = self
            .inflight
            .iter()
            .filter(|(_, entry)| now >= entry.deadline)
            .map(|(id, _)| id.clone())
            .collect();

        for id in expired {
            self.inflight.remove(&id);
            self.metrics.requests_failed += 1;
            self.metrics.timeouts += 1;
            if self.inflight.is_empty() && self.state == State::Busy {
                self.state = State::Ready;
            }
            events.push(SessionEvent::RequestExpired { id });
        }

        events
    }

    fn close_internal(&mut self, reason: CloseReason) {
        if self.state == State::Closed {
            return;
        }
        self.state = State::Closed;
        self.inflight.clear();
        self.dedup = IdempotencyStore::new(self.config.dedup_capacity);
        self.metrics.sessions_closed += 1;
        if matches!(
            reason,
            CloseReason::HandshakeTimeout | CloseReason::IdleTimeout
        ) {
            self.metrics.timeouts += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::afxd::clock::ManualClock;
    use crate::afxd::message::{IncomingNotification, IncomingRequest};
    use crate::afxd::testutil::Prng;
    use serde_json::json;

    fn config() -> SessionConfig {
        SessionConfig::new(
            1,
            1024,
            4096,
            8,
            4,
            2,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .expect("valid config")
    }

    fn config_with(request_timeout: Duration) -> SessionConfig {
        SessionConfig::new(
            1,
            1024,
            4096,
            8,
            4,
            8,
            Duration::from_secs(5),
            Duration::from_secs(5),
            request_timeout,
        )
        .expect("valid config")
    }

    fn new_session(token: Option<&str>) -> (Session<ManualClock>, ManualClock) {
        let clock = ManualClock::new();
        let session =
            Session::new(7, config(), clock.clone()).with_auth_token(token.map(str::to_owned));
        (session, clock)
    }

    fn hello(
        max_frame_bytes: usize,
        max_message_bytes: usize,
        max_chunks: u32,
        max_inflight: usize,
        token: Option<&str>,
    ) -> Hello {
        Hello {
            api_version: 1,
            max_frame_bytes,
            max_message_bytes,
            max_chunks,
            max_inflight,
            token: token.map(str::to_owned),
        }
    }

    fn request(id: u64, idempotency_key: Option<&str>) -> IncomingMessage {
        IncomingMessage::Request(IncomingRequest {
            id: RequestId::Number(id),
            method: "ping".to_owned(),
            params: json!({}),
            idempotency_key: idempotency_key.map(str::to_owned),
        })
    }

    fn notification(method: &str) -> IncomingMessage {
        IncomingMessage::Notification(IncomingNotification {
            method: method.to_owned(),
            params: json!({}),
            idempotency_key: None,
        })
    }

    fn ok_response(id: u64, value: &str) -> Response {
        Response::ok(RequestId::Number(id), json!(value))
    }

    fn expect_request(accepted: Accepted) -> Accepted {
        match accepted {
            Accepted::Request { .. } => accepted,
            Accepted::Notification => panic!("expected a request"),
            Accepted::Duplicate(_) => panic!("expected a new request"),
        }
    }

    #[test]
    fn handshake_negotiates_minimum_limits() {
        let (mut session, _clock) = new_session(None);
        assert_eq!(session.state(), State::New);
        assert_eq!(session.inflight_len(), 0);

        let negotiation = session
            .handshake(hello(512, 2048, 4, 2, None))
            .expect("handshake");
        assert_eq!(negotiation.protocol_version, 1);
        assert_eq!(negotiation.max_frame_bytes, 512);
        assert_eq!(negotiation.max_message_bytes, 2048);
        assert_eq!(negotiation.max_chunks, 4);
        assert_eq!(negotiation.max_inflight, 2);
        assert_eq!(session.state(), State::Ready);
        assert_eq!(session.metrics().sessions_started, 1);
    }

    #[test]
    fn handshake_accepts_when_peer_limits_are_larger() {
        let (mut session, _clock) = new_session(None);
        let negotiation = session
            .handshake(hello(4096, 8192, 32, 8, None))
            .expect("handshake");
        assert_eq!(negotiation.max_frame_bytes, 1024);
        assert_eq!(negotiation.max_message_bytes, 4096);
        assert_eq!(negotiation.max_chunks, 8);
        assert_eq!(negotiation.max_inflight, 4);
    }

    #[test]
    fn handshake_rejects_wrong_token_and_closes() {
        let (mut session, _clock) = new_session(Some("correct-token"));
        let error = session
            .handshake(hello(1024, 4096, 8, 4, Some("wrong-token")))
            .expect_err("wrong token");
        assert_eq!(error, Error::AuthFailed);
        assert_eq!(session.state(), State::Closed);
        assert_eq!(session.metrics().handshake_failures, 1);
        assert_eq!(session.metrics().sessions_closed, 1);
    }

    #[test]
    fn handshake_rejects_missing_token_when_required() {
        let (mut session, _clock) = new_session(Some("correct-token"));
        assert_eq!(
            session
                .handshake(hello(1024, 4096, 8, 4, None))
                .expect_err("missing token"),
            Error::AuthFailed
        );
        assert_eq!(session.state(), State::Closed);
    }

    #[test]
    fn handshake_rejects_version_mismatch_and_closes() {
        let (mut session, _clock) = new_session(None);
        let mut hello = hello(1024, 4096, 8, 4, None);
        hello.api_version = 2;
        assert_eq!(
            session.handshake(hello).expect_err("version"),
            Error::HandshakeFailed("api_version mismatch")
        );
        assert_eq!(session.state(), State::Closed);
        assert_eq!(session.metrics().handshake_failures, 1);
    }

    #[test]
    fn inflight_window_and_busy_ready_transitions() {
        let (mut session, _clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 2, None))
            .expect("handshake");

        expect_request(session.accept(request(1, None)).expect("request 1"));
        expect_request(session.accept(request(2, None)).expect("request 2"));
        assert_eq!(session.state(), State::Busy);
        assert_eq!(session.inflight_len(), 2);
        assert_eq!(session.metrics().inflight_peak, 2);

        assert_eq!(
            session.accept(request(3, None)).expect_err("window full"),
            Error::Overloaded { limit: 2 }
        );
        assert_eq!(session.inflight_len(), 2);

        session
            .complete(&RequestId::Number(1), ok_response(1, "one"))
            .unwrap();
        assert_eq!(session.state(), State::Busy);
        assert_eq!(session.inflight_len(), 1);

        session
            .complete(&RequestId::Number(2), ok_response(2, "two"))
            .unwrap();
        assert_eq!(session.state(), State::Ready);
        assert_eq!(session.inflight_len(), 0);
        assert_eq!(session.metrics().requests_started, 2);
        assert_eq!(session.metrics().requests_completed, 2);
    }

    #[test]
    fn duplicate_idempotency_key_returns_cached_response() {
        let (mut session, _clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 4, None))
            .expect("handshake");

        expect_request(session.accept(request(1, Some("key-1"))).expect("first"));
        session
            .complete(&RequestId::Number(1), ok_response(1, "first"))
            .unwrap();

        match session
            .accept(request(2, Some("key-1")))
            .expect("duplicate")
        {
            Accepted::Duplicate(response) => {
                assert_eq!(response.id, RequestId::Number(2));
                assert_eq!(response.result, Some(json!("first")));
            }
            other => panic!("expected duplicate, got {other:?}"),
        }
        assert_eq!(session.inflight_len(), 0);
        assert_eq!(session.metrics().duplicates_served, 1);
        assert_eq!(session.metrics().requests_started, 1);
        assert_eq!(session.metrics().requests_completed, 1);
    }

    #[test]
    fn duplicate_idempotency_key_while_in_flight_is_rejected() {
        let (mut session, _clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 4, None))
            .expect("handshake");

        expect_request(session.accept(request(1, Some("key-2"))).expect("first"));
        assert_eq!(
            session
                .accept(request(2, Some("key-2")))
                .expect_err("duplicate in flight"),
            Error::DuplicateInFlight
        );
        assert_eq!(session.metrics().duplicates_in_flight, 1);
        assert_eq!(session.inflight_len(), 1);

        session
            .complete(&RequestId::Number(1), ok_response(1, "done"))
            .unwrap();
        match session.accept(request(3, Some("key-2"))) {
            Ok(Accepted::Duplicate(_)) => {}
            other => panic!("expected cached duplicate after completion, got {other:?}"),
        }
    }

    #[test]
    fn dedup_window_is_bounded() {
        let (mut session, _clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 8, None))
            .expect("handshake");

        for (id, key) in [(1, "a"), (2, "b"), (3, "c")] {
            expect_request(session.accept(request(id, Some(key))).expect("request"));
            session
                .complete(&RequestId::Number(id), ok_response(id, key))
                .unwrap();
        }
        assert_eq!(session.metrics().dedup_evictions, 1);
        assert_eq!(session.dedup_len_for_test(), 2);

        // "a" was evicted, so this is a new request, not a duplicate.
        expect_request(
            session
                .accept(request(4, Some("a")))
                .expect("evicted key is new"),
        );
        assert_eq!(session.metrics().duplicates_served, 0);
        session
            .complete(&RequestId::Number(4), ok_response(4, "a-again"))
            .unwrap();
    }

    #[test]
    fn closing_blocks_new_requests_and_closes_after_inflight() {
        let (mut session, _clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 4, None))
            .expect("handshake");
        expect_request(session.accept(request(1, None)).expect("request"));

        session.begin_close().expect("begin close");
        assert_eq!(session.state(), State::Closing);
        assert_eq!(
            session.accept(request(2, None)).expect_err("closing"),
            Error::Closing
        );

        session
            .complete(&RequestId::Number(1), ok_response(1, "done"))
            .unwrap();
        assert_eq!(session.state(), State::Closed);
        assert_eq!(session.inflight_len(), 0);
        assert_eq!(session.metrics().sessions_closed, 1);
    }

    #[test]
    fn idle_close_when_nothing_in_flight() {
        let (mut session, mut clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 4, None))
            .expect("handshake");
        session.begin_close().expect("begin close");
        assert_eq!(session.state(), State::Closing);

        clock.advance(Duration::from_secs(1));
        let events = session.poll_timeouts();
        assert_eq!(
            events,
            vec![SessionEvent::Closed {
                reason: CloseReason::ClosingCompleted,
            }]
        );
        assert_eq!(session.state(), State::Closed);
    }

    #[test]
    fn handshake_timeout_closes() {
        let (mut session, mut clock) = new_session(None);
        clock.advance(Duration::from_secs(5));
        let events = session.poll_timeouts();
        assert_eq!(
            events,
            vec![SessionEvent::Closed {
                reason: CloseReason::HandshakeTimeout,
            }]
        );
        assert_eq!(session.state(), State::Closed);
        assert_eq!(session.metrics().timeouts, 1);
        assert_eq!(session.metrics().sessions_closed, 1);
    }

    #[test]
    fn idle_timeout_closes_ready_session() {
        let (mut session, mut clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 4, None))
            .expect("handshake");
        clock.advance(Duration::from_secs(5));
        let events = session.poll_timeouts();
        assert_eq!(
            events,
            vec![SessionEvent::Closed {
                reason: CloseReason::IdleTimeout,
            }]
        );
        assert_eq!(session.state(), State::Closed);
        assert_eq!(session.metrics().timeouts, 1);
    }

    #[test]
    fn request_timeout_expires_and_frees_the_slot() {
        let mut clock = ManualClock::new();
        let mut session = Session::new(9, config_with(Duration::from_millis(100)), clock.clone());
        session
            .handshake(hello(1024, 4096, 8, 4, None))
            .expect("handshake");
        expect_request(session.accept(request(1, None)).expect("request"));
        assert_eq!(session.state(), State::Busy);

        clock.advance(Duration::from_millis(100));
        let events = session.poll_timeouts();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            SessionEvent::RequestExpired {
                id: RequestId::Number(1)
            }
        );
        assert_eq!(session.inflight_len(), 0);
        assert_eq!(session.state(), State::Ready);
        assert_eq!(session.metrics().requests_failed, 1);
        assert_eq!(session.metrics().timeouts, 1);

        expect_request(
            session
                .accept(request(2, None))
                .expect("request after timeout"),
        );
    }

    #[test]
    fn notifications_do_not_consume_inflight_and_reject_keys() {
        let (mut session, _clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 4, None))
            .expect("handshake");

        assert!(matches!(
            session.accept(notification("progress")),
            Ok(Accepted::Notification)
        ));
        assert_eq!(session.inflight_len(), 0);
        assert_eq!(session.state(), State::Ready);
        assert_eq!(session.metrics().notifications_received, 1);

        let keyed = IncomingMessage::Notification(IncomingNotification {
            method: "progress".to_owned(),
            params: json!({}),
            idempotency_key: Some("nope".to_owned()),
        });
        assert_eq!(
            session.accept(keyed).expect_err("keyed notification"),
            Error::InvalidNotification
        );
    }

    #[test]
    fn notifications_before_handshake_are_not_ready() {
        let (mut session, _clock) = new_session(None);
        assert_eq!(
            session.accept(notification("ping")).expect_err("not ready"),
            Error::NotReady
        );
    }

    #[test]
    fn complete_requires_matching_id_and_known_request() {
        let (mut session, _clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 4, None))
            .expect("handshake");
        expect_request(session.accept(request(7, None)).expect("request"));

        assert_eq!(
            session
                .complete(&RequestId::Number(8), ok_response(7, "wrong"))
                .expect_err("id mismatch"),
            Error::IdMismatch
        );
        assert_eq!(session.inflight_len(), 1);

        assert_eq!(
            session
                .complete(&RequestId::Number(99), ok_response(99, "unknown"))
                .expect_err("unknown"),
            Error::UnknownRequest
        );

        session
            .complete(&RequestId::Number(7), ok_response(7, "right"))
            .unwrap();
        assert_eq!(session.state(), State::Ready);
    }

    #[test]
    fn close_before_handshake_is_shutdown() {
        let (mut session, _clock) = new_session(None);
        session.begin_close().expect("close");
        assert_eq!(session.state(), State::Closed);
        assert_eq!(session.metrics().sessions_closed, 1);
        assert_eq!(
            session.accept(request(1, None)).expect_err("closed"),
            Error::SessionClosed
        );
    }

    #[test]
    fn property_valid_sequences_keep_inflight_and_state_consistent() {
        let mut prng = Prng::new(0x5345_5353_494f_4e31); // SESSION1
        let (mut session, _clock) = new_session(None);
        session
            .handshake(hello(1024, 4096, 8, 8, None))
            .expect("handshake");

        let mut outstanding: Vec<u64> = Vec::new();
        let mut next_id = 1u64;
        for _ in 0..300 {
            match prng.below(100) {
                0..=44 => {
                    let id = next_id;
                    next_id += 1;
                    match session.accept(request(id, None)) {
                        Ok(Accepted::Request { .. }) => outstanding.push(id),
                        Ok(Accepted::Duplicate(_)) => unreachable!("no dedup keys here"),
                        Ok(Accepted::Notification) => {
                            unreachable!("notifications in property test")
                        }
                        Err(Error::Overloaded { .. }) => {}
                        Err(Error::Closing) => {}
                        Err(error) => panic!("unexpected accept error: {error}"),
                    }
                }
                45..=74 if !outstanding.is_empty() => {
                    let position = prng.below(outstanding.len());
                    let id = outstanding.remove(position);
                    session
                        .complete(&RequestId::Number(id), ok_response(id, "ok"))
                        .unwrap();
                }
                75..=84 => {
                    let _ = session.begin_close();
                }
                85..=94 => {
                    let events = session.poll_timeouts();
                    assert!(events.is_empty(), "no clock advances in this test");
                    let _ = events;
                }
                _ => {}
            }

            assert_eq!(session.inflight_len(), outstanding.len());
            assert!(matches!(
                session.state(),
                State::Ready | State::Busy | State::Closing | State::Closed
            ));
            if session.state() == State::Closed {
                break;
            }
            if session.state() == State::Closing && outstanding.is_empty() {
                // Drive the close to completion without advancing the clock.
                session.poll_timeouts();
            }
            if session.state() == State::Closed {
                break;
            }
        }
    }
}
