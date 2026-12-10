//! Testes dos endpoints com um WhatsApp falso (sem rede).

use std::sync::Mutex;

use anyhow::Result;
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::*;
use crate::model::{ChatAction, ConnState, MediaRef, Message, MessageAction, MessageKind, Quote};
use crate::store::Db;
use crate::wa::{OutgoingMedia, Sent, UnreadRef, WaEvent};

const TOKEN: &str = "segredo";
const ORIGIN: &str = "http://127.0.0.1:5173";
const A: &str = "111@s.whatsapp.net";

#[derive(Default)]
struct FakeWa {
  sent: Mutex<Vec<(String, String)>>,
  read: Mutex<Vec<(String, Vec<String>)>>,
  offline: bool,
  actions: Mutex<Vec<(String, ChatAction)>>,
  uploads: Mutex<Vec<OutgoingMedia>>,
  quotes: Mutex<Vec<Quote>>,
  msg_actions: Mutex<Vec<(String, MessageAction)>>,
  forwards: Mutex<Vec<(String, String)>>,
  history_requests: Mutex<Vec<(String, u32)>>,
  /// Com QR: o "WhatsApp" está esperando o pareamento.
  qr: Option<String>,
  reading: Mutex<Vec<bool>>,
  reactions: Mutex<Vec<(String, String)>>,
  watched: Mutex<Vec<String>>,
  edits: Mutex<Vec<(String, String)>>,
  contact_resyncs: Mutex<u32>,
}

#[async_trait]
impl WhatsApp for FakeWa {
  fn state(&self) -> ConnState {
    if self.qr.is_some() {
      ConnState::WaitingQr
    } else if self.offline {
      ConnState::Disconnected
    } else {
      ConnState::Connected
    }
  }

  async fn watch_presence(&self, chat_jids: &[String]) -> Result<()> {
    *self.watched.lock().unwrap() = chat_jids.to_vec();
    Ok(())
  }

  fn pairing_qr(&self) -> Option<String> {
    self.qr.clone()
  }

  async fn send_text(&self, chat_jid: &str, text: &str, quote: Option<&Quote>) -> Result<Sent> {
    let mut sent = self.sent.lock().unwrap();
    sent.push((chat_jid.into(), text.into()));
    if let Some(q) = quote {
      self.quotes.lock().unwrap().push(q.clone());
    }
    Ok(Sent {
      id: format!("out-{}", sent.len()),
      ts: 1_000,
    })
  }

  async fn send_media(&self, _chat_jid: &str, media: OutgoingMedia) -> Result<(Sent, MediaRef)> {
    let mut uploads = self.uploads.lock().unwrap();
    let r = MediaRef {
      kind: media.kind,
      direct_path: "/up/1".into(),
      media_key: Some(vec![1; 32]),
      file_sha256: vec![2; 32],
      file_enc_sha256: Some(vec![3; 32]),
      file_length: media.bytes.len() as u64,
      mimetype: Some(media.mimetype.clone()),
      width: media.width,
      height: media.height,
      seconds: media.seconds,
      file_name: media.file_name.clone(),
      sound: None,
    };
    uploads.push(media);
    Ok((
      Sent {
        id: format!("up-{}", uploads.len()),
        ts: 2_000,
      },
      r,
    ))
  }

  async fn edit_text(&self, msg: &Message, text: &str) -> Result<()> {
    self
      .edits
      .lock()
      .unwrap()
      .push((msg.id.clone(), text.into()));
    Ok(())
  }

  async fn message_action(&self, msg: &Message, action: MessageAction) -> Result<()> {
    self
      .msg_actions
      .lock()
      .unwrap()
      .push((msg.id.clone(), action));
    Ok(())
  }

  async fn react(&self, msg: &Message, emoji: &str) -> Result<()> {
    self
      .reactions
      .lock()
      .unwrap()
      .push((msg.id.clone(), emoji.into()));
    Ok(())
  }

  async fn forward(&self, to_jid: &str, msg: &Message, _media: Option<&MediaRef>) -> Result<Sent> {
    let mut f = self.forwards.lock().unwrap();
    f.push((to_jid.into(), msg.id.clone()));
    Ok(Sent {
      id: format!("fwd-{}", f.len()),
      ts: 3_000,
    })
  }

  async fn request_history(&self, anchor: &Message, count: u32) -> Result<()> {
    self
      .history_requests
      .lock()
      .unwrap()
      .push((anchor.id.clone(), count));
    Ok(())
  }

  async fn chat_action(&self, chat_jid: &str, action: ChatAction) -> Result<()> {
    self.actions.lock().unwrap().push((chat_jid.into(), action));
    Ok(())
  }

  async fn mark_read(&self, chat_jid: &str, unread: &[UnreadRef]) -> Result<()> {
    let ids = unread.iter().map(|u| u.id.clone()).collect();
    self.read.lock().unwrap().push((chat_jid.into(), ids));
    Ok(())
  }

  async fn download_media(&self, media: &MediaRef) -> Result<Vec<u8>> {
    Ok(format!("bytes de {}", media.direct_path).into_bytes())
  }

  async fn profile_picture(&self, jid: &str, full: bool) -> Result<Option<Vec<u8>>> {
    match jid {
      A if full => Ok(Some(b"foto grande".to_vec())),
      A => Ok(Some(b"foto".to_vec())),
      "erro@s.whatsapp.net" => Err(anyhow::anyhow!("privado")),
      _ => Ok(None),
    }
  }

  async fn channels(&self) -> Result<Vec<(String, String)>> {
    Ok(vec![])
  }

  async fn groups(&self) -> Result<Vec<(String, String)>> {
    Ok(vec![])
  }

  async fn chat_title(&self, _jid: &str) -> Result<Option<String>> {
    Ok(None)
  }

  async fn resync_contacts(&self) -> Result<()> {
    *self.contact_resyncs.lock().unwrap() += 1;
    Ok(())
  }

  async fn phone_for_lid(&self, _lid_jid: &str) -> Result<Option<String>> {
    Ok(None)
  }

  async fn lookup_phone(&self, digits: &str) -> Result<Option<(String, Option<String>)>> {
    // Só o 5511999998888 tem WhatsApp, e responde sem o 9 a mais, com @lid.
    Ok(
      (digits == "5511999998888")
        .then(|| ("551199998888@s.whatsapp.net".into(), Some("77@lid".into()))),
    )
  }

  fn set_reading(&self, reading: bool) {
    self.reading.lock().unwrap().push(reading);
  }

  async fn shutdown(&self) {}
}

struct Harness {
  app: Router,
  wa: Arc<FakeWa>,
  store: Store,
  events: broadcast::Sender<ApiEvent>,
  stop: watch::Sender<bool>,
}

fn harness_with(wa: FakeWa) -> Harness {
  let store = Store::new(Db::open_in_memory().unwrap());
  let wa = Arc::new(wa);
  let (events, _) = broadcast::channel(64);
  let (stop, shutdown) = watch::channel(false);
  let state = AppState {
    store: store.clone(),
    wa: wa.clone(),
    events: events.clone(),
    token: TOKEN.into(),
    limiter: Arc::new(RateLimiter::new(2)),
    shutdown,
  };
  Harness {
    app: router(state, ORIGIN, None).unwrap(),
    wa,
    store,
    events,
    stop,
  }
}

fn harness() -> Harness {
  harness_with(FakeWa::default())
}

fn incoming(id: &str, ts: i64, is_read: bool) -> Message {
  Message {
    id: id.into(),
    chat_jid: A.into(),
    sender_jid: Some(A.into()),
    sender_name: None,
    from_me: false,
    ts,
    kind: MessageKind::Text,
    body: Some(format!("oi {id}")),
    quoted_id: None,
    status: None,
    is_read,
    media: None,
    edited: false,
    starred: false,
    pinned: false,
    mentions: vec![],
    reactions: vec![],
  }
}

async fn seed(h: &Harness, msgs: Vec<Message>) {
  h.store
    .run(move |db| {
      for m in &msgs {
        db.insert_message(m)?;
      }
      Ok(())
    })
    .await
    .unwrap();
}

async fn call(h: &Harness, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
  let mut req = Request::builder()
    .method(method)
    .uri(uri)
    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
  let body = match body {
    Some(v) => {
      req = req.header(header::CONTENT_TYPE, "application/json");
      Body::from(v.to_string())
    }
    None => Body::empty(),
  };
  let resp = h
    .app
    .clone()
    .oneshot(req.body(body).unwrap())
    .await
    .unwrap();
  let status = resp.status();
  let bytes = resp.into_body().collect().await.unwrap().to_bytes();
  let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
  (status, json)
}

#[tokio::test]
async fn rejects_missing_or_wrong_token() {
  let h = harness();
  let resp = h
    .app
    .clone()
    .oneshot(Request::get("/api/chats").body(Body::empty()).unwrap())
    .await
    .unwrap();
  assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

  let resp = h
    .app
    .clone()
    .oneshot(
      Request::get("/api/chats")
        .header(header::AUTHORIZATION, "Bearer errado")
        .body(Body::empty())
        .unwrap(),
    )
    .await
    .unwrap();
  assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

  // Token na query só vale para o SSE.
  let resp = h
    .app
    .clone()
    .oneshot(
      Request::get(format!("/api/chats?token={TOKEN}"))
        .body(Body::empty())
        .unwrap(),
    )
    .await
    .unwrap();
  assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn healthz_needs_no_token() {
  let h = harness();
  let resp = h
    .app
    .clone()
    .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
    .await
    .unwrap();
  assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn status_reports_connection() {
  let h = harness();
  let (code, body) = call(&h, "GET", "/api/status", None).await;
  assert_eq!(code, StatusCode::OK);
  assert_eq!(body, json!({ "state": "connected", "connected": true }));
}

#[tokio::test]
async fn lists_chats_by_activity() {
  let h = harness();
  let mut b = incoming("1", 500, false);
  b.chat_jid = "222@s.whatsapp.net".into();
  seed(&h, vec![incoming("1", 100, false), b]).await;

  let (code, body) = call(&h, "GET", "/api/chats", None).await;
  assert_eq!(code, StatusCode::OK);
  assert_eq!(body[0]["jid"], "222@s.whatsapp.net");
  assert_eq!(body[1]["jid"], A);
  assert_eq!(body[1]["unread_count"], 1);
  assert_eq!(body[1]["last_msg_preview"], "oi 1");

  let (_, page) = call(&h, "GET", "/api/chats?limit=1", None).await;
  assert_eq!(page.as_array().unwrap().len(), 1);
  let (code, _) = call(&h, "GET", "/api/chats?limit=0", None).await;
  assert_eq!(code, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn messages_include_all_unread_and_marker() {
  let h = harness();
  let mut msgs: Vec<_> = (1..=5)
    .map(|i| incoming(&i.to_string(), i * 10, true))
    .collect();
  msgs.extend((6..=9).map(|i| incoming(&i.to_string(), i * 10, false)));
  seed(&h, msgs).await;

  // limit=2, mas há 4 não lidas: vêm as 4.
  let (code, body) = call(&h, "GET", &format!("/api/chats/{A}/messages?limit=2"), None).await;
  assert_eq!(code, StatusCode::OK);
  assert_eq!(body["first_unread_id"], "6");
  let ids: Vec<_> = body["messages"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["id"].as_str().unwrap())
    .collect();
  assert_eq!(ids, ["6", "7", "8", "9"]);
  assert_eq!(body["has_more"], true);

  let (_, older) = call(
    &h,
    "GET",
    &format!("/api/chats/{A}/messages?before=60&limit=2"),
    None,
  )
  .await;
  let ids: Vec<_> = older["messages"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["id"].as_str().unwrap())
    .collect();
  assert_eq!(ids, ["4", "5"]);
  assert_eq!(older["has_more"], true);

  let (_, oldest) = call(
    &h,
    "GET",
    &format!("/api/chats/{A}/messages?before=20&limit=5"),
    None,
  )
  .await;
  assert_eq!(oldest["messages"].as_array().unwrap().len(), 1);
  // Acabou o que está guardado, mas o celular ainda pode ter mais antigas.
  assert_eq!(oldest["has_more"], true);
}

#[tokio::test]
async fn messages_unknown_chat_and_bad_jid() {
  let h = harness();
  let (code, _) = call(&h, "GET", "/api/chats/999-1@g.us/messages", None).await;
  assert_eq!(code, StatusCode::NOT_FOUND);
  // Pessoa sem conversa ainda (contato da agenda): vazia, e dá para pedir ao celular.
  let (code, body) = call(&h, "GET", "/api/chats/999@s.whatsapp.net/messages", None).await;
  assert_eq!(code, StatusCode::OK);
  assert_eq!(body["messages"].as_array().unwrap().len(), 0);
  assert_eq!(body["has_more"], true);
  let (code, _) = call(&h, "GET", "/api/chats/sem-arroba/messages", None).await;
  assert_eq!(code, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn mark_read_calls_whatsapp_then_clears() {
  let h = harness();
  seed(&h, vec![incoming("1", 10, false), incoming("2", 20, false)]).await;
  let mut rx = h.events.subscribe();

  let (code, body) = call(&h, "POST", &format!("/api/chats/{A}/read"), None).await;
  assert_eq!(code, StatusCode::OK);
  assert_eq!(body["unread_count"], 0);
  assert_eq!(
    *h.wa.read.lock().unwrap(),
    vec![(A.to_string(), vec!["1".to_string(), "2".to_string()])]
  );
  assert!(matches!(rx.recv().await.unwrap(), ApiEvent::ChatUpdated(c) if c.unread_count == 0));
}

#[tokio::test]
async fn send_validates_stores_and_rate_limits() {
  let h = harness();
  seed(&h, vec![incoming("1", 10, true)]).await;
  let uri = format!("/api/chats/{A}/send");

  let (code, _) = call(&h, "POST", &uri, Some(json!({ "text": "   " }))).await;
  assert_eq!(code, StatusCode::BAD_REQUEST);

  let (code, body) = call(&h, "POST", &uri, Some(json!({ "text": "olá" }))).await;
  assert_eq!(code, StatusCode::OK);
  assert_eq!(body["from_me"], true);
  assert_eq!(body["status"], "sent");
  let (_, msgs) = call(&h, "GET", &format!("/api/chats/{A}/messages"), None).await;
  assert_eq!(
    msgs["messages"].as_array().unwrap().last().unwrap()["body"],
    "olá"
  );

  // Limite de 2 por segundo: o terceiro é recusado.
  let (code, _) = call(&h, "POST", &uri, Some(json!({ "text": "2" }))).await;
  assert_eq!(code, StatusCode::OK);
  let (code, _) = call(&h, "POST", &uri, Some(json!({ "text": "3" }))).await;
  assert_eq!(code, StatusCode::TOO_MANY_REQUESTS);
  assert_eq!(h.wa.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn send_and_read_need_connection() {
  let h = harness_with(FakeWa {
    offline: true,
    ..Default::default()
  });
  seed(&h, vec![incoming("1", 10, false)]).await;
  let (code, _) = call(
    &h,
    "POST",
    &format!("/api/chats/{A}/send"),
    Some(json!({ "text": "x" })),
  )
  .await;
  assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
  let (code, _) = call(&h, "POST", &format!("/api/chats/{A}/read"), None).await;
  assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn resync_contacts_asks_whatsapp_when_connected() {
  let h = harness();
  let (code, _) = call(&h, "POST", "/api/contacts/resync", None).await;
  assert_eq!(code, StatusCode::NO_CONTENT);
  assert_eq!(*h.wa.contact_resyncs.lock().unwrap(), 1);

  let h = harness_with(FakeWa {
    offline: true,
    ..Default::default()
  });
  let (code, _) = call(&h, "POST", "/api/contacts/resync", None).await;
  assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
  assert_eq!(*h.wa.contact_resyncs.lock().unwrap(), 0);
}

#[tokio::test]
async fn sse_sends_state_then_live_events() {
  let h = harness();
  let resp = h
    .app
    .clone()
    .oneshot(
      Request::get(format!("/api/events?token={TOKEN}"))
        .body(Body::empty())
        .unwrap(),
    )
    .await
    .unwrap();
  assert_eq!(resp.status(), StatusCode::OK);
  let mut body = resp.into_body();

  let first = next_chunk(&mut body).await;
  assert!(first.contains("event: connection.state"), "{first}");

  // Simula uma mensagem chegando do WhatsApp pelo ingest.
  let out = crate::ingest::apply(
    &h.store,
    crate::wa::WaEvent::Message {
      msg: incoming("9", 99, false),
      media: None,
    },
  )
  .await
  .unwrap();
  for ev in out {
    h.events.send(ev).unwrap();
  }
  let second = next_chunk(&mut body).await;
  assert!(second.contains("event: message.new"), "{second}");
  assert!(second.contains("\"id\":\"9\""), "{second}");
}

#[tokio::test]
async fn sse_ends_on_shutdown() {
  let h = harness();
  let resp = h
    .app
    .clone()
    .oneshot(
      Request::get(format!("/api/events?token={TOKEN}"))
        .body(Body::empty())
        .unwrap(),
    )
    .await
    .unwrap();
  let mut body = resp.into_body();
  next_chunk(&mut body).await;
  h.stop.send(true).unwrap();
  let end = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
    .await
    .expect("SSE não encerrou");
  assert!(end.is_none(), "stream deveria terminar");
}

#[tokio::test]
async fn cors_allows_only_front_origin() {
  let h = harness();
  let preflight = |origin: &str| {
    Request::builder()
      .method("OPTIONS")
      .uri("/api/chats")
      .header(header::ORIGIN, origin)
      .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
      .body(Body::empty())
      .unwrap()
  };
  let ok = h.app.clone().oneshot(preflight(ORIGIN)).await.unwrap();
  assert_eq!(ok.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], ORIGIN);
  let bad = h
    .app
    .clone()
    .oneshot(preflight("http://evil.example"))
    .await
    .unwrap();
  // Com origem fixa, a resposta sempre nomeia o front; o navegador da outra
  // origem compara e bloqueia.
  let allowed = bad.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN);
  assert!(allowed.is_none_or(|v| v == ORIGIN));
}

async fn next_chunk(body: &mut Body) -> String {
  let frame = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
    .await
    .expect("SSE sem evento")
    .expect("SSE terminou")
    .unwrap();
  String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap()
}

/// GET cru (sem JSON): status, Content-Type, Cache-Control e corpo.
async fn get_raw(h: &Harness, uri: &str) -> (StatusCode, Option<String>, Option<String>, Vec<u8>) {
  let req = Request::get(uri)
    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
    .body(Body::empty())
    .unwrap();
  let resp = h.app.clone().oneshot(req).await.unwrap();
  let hv = |name| {
    resp
      .headers()
      .get(name)
      .and_then(|v| v.to_str().ok())
      .map(str::to_string)
  };
  let (ct, cc) = (hv(header::CONTENT_TYPE), hv(header::CACHE_CONTROL));
  let status = resp.status();
  let body = resp
    .into_body()
    .collect()
    .await
    .unwrap()
    .to_bytes()
    .to_vec();
  (status, ct, cc, body)
}

fn media_ref(kind: MessageKind, mimetype: &str) -> MediaRef {
  MediaRef {
    kind,
    direct_path: "/v/t62/abc".into(),
    media_key: Some(vec![1; 32]),
    file_sha256: vec![2; 32],
    file_enc_sha256: Some(vec![3; 32]),
    file_length: 10,
    mimetype: Some(mimetype.into()),
    width: Some(800),
    height: Some(600),
    seconds: None,
    file_name: None,
    sound: None,
  }
}

#[tokio::test]
async fn media_is_downloaded_on_demand_and_not_cached() {
  let h = harness();
  let mut photo = incoming("foto", 10, true);
  photo.kind = MessageKind::Image;
  let mut evil = incoming("html", 20, true);
  evil.kind = MessageKind::Image;
  seed(&h, vec![photo, evil, incoming("texto", 30, true)]).await;
  h.store
    .run(|db| {
      db.insert_media(A, "foto", &media_ref(MessageKind::Image, "image/jpeg"))?;
      db.insert_media(A, "html", &media_ref(MessageKind::Image, "text/html"))
    })
    .await
    .unwrap();

  let (status, json) = call(&h, "GET", &format!("/api/chats/{A}/messages"), None).await;
  assert_eq!(status, StatusCode::OK);
  let msgs = json["messages"].as_array().unwrap();
  assert_eq!(
    msgs[0]["media"],
    json!({
      "size": 10,
      "mimetype": "image/jpeg",
      "width": 800,
      "height": 600,
      "seconds": null,
      "file_name": null,
      "sound": false
    })
  );
  assert!(msgs[2].get("media").is_none(), "texto não tem mídia");

  let (status, ct, cc, body) = get_raw(&h, &format!("/api/chats/{A}/messages/foto/media")).await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(ct.as_deref(), Some("image/jpeg"));
  assert_eq!(cc.as_deref(), Some("no-store"));
  assert_eq!(body, b"bytes de /v/t62/abc");

  // Mimetype vindo de quem mandou não vira text/html.
  let (_, ct, _, _) = get_raw(&h, &format!("/api/chats/{A}/messages/html/media")).await;
  assert_eq!(ct.as_deref(), Some("image/jpeg"));

  let (status, ..) = get_raw(&h, &format!("/api/chats/{A}/messages/texto/media")).await;
  assert_eq!(status, StatusCode::NOT_FOUND);
  let (status, ..) = get_raw(&h, &format!("/api/chats/{A}/messages/a%2Fb/media")).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn avatar_returns_picture_or_no_content() {
  let h = harness();
  let (status, ct, cc, body) = get_raw(&h, &format!("/api/chats/{A}/avatar")).await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(ct.as_deref(), Some("image/jpeg"));
  assert_eq!(cc.as_deref(), Some("no-store"));
  assert_eq!(body, b"foto");
  let (status, _, _, body) = get_raw(&h, &format!("/api/chats/{A}/picture")).await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(body, b"foto grande");
  for jid in ["sem@s.whatsapp.net", "erro@s.whatsapp.net"] {
    let (status, ..) = get_raw(&h, &format!("/api/chats/{jid}/avatar")).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{jid}");
  }
}

#[tokio::test]
async fn media_and_avatar_need_connection() {
  let h = harness_with(FakeWa {
    offline: true,
    ..Default::default()
  });
  let (status, ..) = get_raw(&h, &format!("/api/chats/{A}/avatar")).await;
  assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn send_refuses_status_and_channels() {
  let h = harness();
  for jid in ["status@broadcast", "120363000000000000@newsletter"] {
    let (status, _) = call(
      &h,
      "POST",
      &format!("/api/chats/{jid}/send"),
      Some(json!({ "text": "oi" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{jid}");
  }
  assert!(
    h.wa.sent.lock().unwrap().is_empty(),
    "nada pode ser enviado"
  );
}

#[tokio::test]
async fn pairing_needs_token_and_shows_qr_only_while_waiting() {
  let req = || {
    Request::get("/api/pairing")
      .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
      .body(Body::empty())
      .unwrap()
  };

  let waiting = harness_with(FakeWa {
    qr: Some("2@abc,def,ghi".into()),
    ..Default::default()
  });
  // Sem token, nada de QR: quem o ler conecta o próprio celular a este servidor.
  let anon = Request::get("/api/pairing").body(Body::empty()).unwrap();
  let resp = waiting.app.clone().oneshot(anon).await.unwrap();
  assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

  let resp = waiting.app.clone().oneshot(req()).await.unwrap();
  assert_eq!(resp.status(), StatusCode::OK);
  let body: Value =
    serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
  assert_eq!(body["state"], "waiting_qr");
  assert!(body["qr_svg"].as_str().unwrap().starts_with("<?xml"));

  // Pareado: nada de QR.
  let paired = harness();
  let resp = paired.app.clone().oneshot(req()).await.unwrap();
  let body: Value =
    serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
  assert_eq!(body["state"], "connected");
  assert!(body["qr_svg"].is_null());
}

#[tokio::test]
async fn video_and_audio_get_safe_types() {
  let h = harness();
  let mut vid = incoming("vid", 10, true);
  vid.kind = MessageKind::Video;
  let mut voz = incoming("voz", 20, true);
  voz.kind = MessageKind::Audio;
  let mut fake = incoming("fake", 30, true);
  fake.kind = MessageKind::Audio;
  seed(&h, vec![vid, voz, fake]).await;
  h.store
    .run(|db| {
      let with = |kind, mime: &str, seconds| MediaRef {
        seconds,
        ..media_ref(kind, mime)
      };
      db.insert_media(A, "vid", &with(MessageKind::Video, "video/mp4", Some(42)))?;
      db.insert_media(
        A,
        "voz",
        &with(MessageKind::Audio, "audio/ogg; codecs=opus", Some(7)),
      )?;
      db.insert_media(A, "fake", &with(MessageKind::Audio, "text/html", None))
    })
    .await
    .unwrap();

  let (_, json) = call(&h, "GET", &format!("/api/chats/{A}/messages"), None).await;
  assert_eq!(json["messages"][0]["media"]["seconds"], 42);
  for (id, want) in [
    ("vid", "video/mp4"),
    ("voz", "audio/ogg"),
    ("fake", "audio/ogg"),
  ] {
    let (status, ct, cc, _) = get_raw(&h, &format!("/api/chats/{A}/messages/{id}/media")).await;
    assert_eq!(status, StatusCode::OK, "{id}");
    assert_eq!(ct.as_deref(), Some(want), "{id}");
    assert_eq!(cc.as_deref(), Some("no-store"), "{id}");
  }
}

async fn act(h: &Harness, action: &str, hours: Option<u32>) -> (StatusCode, Value) {
  let body = match hours {
    Some(hours) => json!({ "action": action, "hours": hours }),
    None => json!({ "action": action }),
  };
  call(h, "POST", &format!("/api/chats/{A}/action"), Some(body)).await
}

#[tokio::test]
async fn chat_actions_go_to_whatsapp_then_to_the_list() {
  let h = harness();
  seed(&h, vec![incoming("1", 10, true)]).await;
  let (status, chat) = act(&h, "pin", None).await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(chat["pinned"], true);

  // Arquivar fica só no app: não vai ao WhatsApp nem mexe na fixação.
  let (_, chat) = act(&h, "archive", None).await;
  assert_eq!(chat["archived"], true);
  assert_eq!(chat["pinned"], true);

  let (_, chat) = act(&h, "mute", Some(8)).await;
  assert_eq!(chat["muted"], true);
  let (_, chat) = act(&h, "unmute", None).await;
  assert_eq!(chat["muted"], false);
  let (_, chat) = act(&h, "mute", None).await;
  assert_eq!(chat["muted"], true, "para sempre");

  let (_, chat) = act(&h, "unread", None).await;
  assert_eq!(chat["unread_count"], 1);

  let sent: Vec<ChatAction> = h
    .wa
    .actions
    .lock()
    .unwrap()
    .iter()
    .map(|(_, a)| *a)
    .collect();
  assert_eq!(sent.len(), 5);
  assert!(!sent.iter().any(|a| matches!(a, ChatAction::Archive(_))));
  assert!(matches!(sent[1], ChatAction::Mute(Some(_))));
  assert_eq!(sent[3], ChatAction::Mute(None));

  let (status, _) = act(&h, "apagar", None).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
  let (status, _) = act(&h, "mute", Some(0)).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
  let (status, _) = call(
    &h,
    "POST",
    "/api/chats/999@s.whatsapp.net/action",
    Some(json!({ "action": "pin" })),
  )
  .await;
  assert_eq!(status, StatusCode::NOT_FOUND);
}

/// POST com corpo cru (arquivo) e Content-Type.
async fn post_file(h: &Harness, uri: &str, mime: &str, bytes: &[u8]) -> (StatusCode, Value) {
  let req = Request::post(uri)
    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
    .header(header::CONTENT_TYPE, mime)
    .body(Body::from(bytes.to_vec()))
    .unwrap();
  let resp = h.app.clone().oneshot(req).await.unwrap();
  let status = resp.status();
  let bytes = resp.into_body().collect().await.unwrap().to_bytes();
  (
    status,
    serde_json::from_slice(&bytes).unwrap_or(Value::Null),
  )
}

#[tokio::test]
async fn sends_files_as_image_video_or_document() {
  let h = harness();
  let (status, msg) = post_file(
    &h,
    &format!("/api/chats/{A}/send-media?name=foto.png&caption=%20olha%20&width=640&height=480"),
    "image/png",
    b"png",
  )
  .await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(msg["kind"], "image");
  assert_eq!(msg["body"], "olha");
  assert_eq!(msg["media"]["width"], 640);

  let (_, msg) = post_file(
    &h,
    &format!("/api/chats/{A}/send-media?seconds=5"),
    "video/mp4",
    b"mp4",
  )
  .await;
  assert_eq!(msg["kind"], "video");

  let kinds: Vec<MessageKind> = h
    .wa
    .uploads
    .lock()
    .unwrap()
    .iter()
    .map(|u| u.kind)
    .collect();
  assert_eq!(kinds, vec![MessageKind::Image, MessageKind::Video]);
}

#[tokio::test]
async fn send_media_refuses_empty_and_read_only_chats() {
  let h = harness();
  let (status, _) = post_file(&h, &format!("/api/chats/{A}/send-media"), "image/png", b"").await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
  let (status, _) = post_file(
    &h,
    "/api/chats/status@broadcast/send-media",
    "image/png",
    b"x",
  )
  .await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
  assert!(h.wa.uploads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sent_document_is_downloaded_as_attachment() {
  let h = harness();
  // GIF vai como documento; sem legenda, o corpo é o nome do arquivo.
  let (_, msg) = post_file(
    &h,
    &format!("/api/chats/{A}/send-media?name=rel%C3%A1t%C3%B3rio%20final.gif"),
    "image/gif",
    b"gif",
  )
  .await;
  assert_eq!(msg["kind"], "doc");
  assert_eq!(msg["body"], "relátório final.gif");
  let id = msg["id"].as_str().unwrap().to_string();

  // O que foi enviado entra na conversa e pode ser baixado de novo; documento sempre
  // como anexo.
  let (_, page) = call(&h, "GET", &format!("/api/chats/{A}/messages"), None).await;
  assert_eq!(page["messages"].as_array().unwrap().len(), 1);
  let req = Request::get(format!("/api/chats/{A}/messages/{id}/media"))
    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
    .body(Body::empty())
    .unwrap();
  let resp = h.app.clone().oneshot(req).await.unwrap();
  assert_eq!(
    resp.headers()[header::CONTENT_TYPE],
    "application/octet-stream"
  );
  assert_eq!(
    resp.headers()[header::CONTENT_DISPOSITION],
    "attachment; filename*=UTF-8''rel%C3%A1t%C3%B3rio%20final.gif"
  );
}

async fn msg_act(h: &Harness, id: &str, body: Value) -> (StatusCode, Value) {
  call(
    h,
    "POST",
    &format!("/api/chats/{A}/messages/{id}/action"),
    Some(body),
  )
  .await
}

#[tokio::test]
async fn message_actions_star_pin_delete_and_report() {
  let h = harness();
  let now = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .unwrap()
    .as_secs() as i64;
  let mut mine = incoming("mine", now, true);
  mine.from_me = true;
  mine.sender_jid = None;
  let mut old = incoming("old", now - 7 * 24 * 3600, true);
  old.from_me = true;
  seed(&h, vec![incoming("in", now, true), mine, old]).await;

  let (status, m) = msg_act(&h, "in", json!({ "action": "star" })).await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(m["starred"], true);
  let (_, m) = msg_act(&h, "in", json!({ "action": "pin", "days": 1 })).await;
  assert_eq!(m["pinned"], true);
  let (_, m) = msg_act(&h, "in", json!({ "action": "unpin" })).await;
  assert_eq!(m["pinned"], false);
  let (status, _) = msg_act(&h, "in", json!({ "action": "pin", "days": 3 })).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);

  // Apagar para todos: só as nossas e dentro do prazo.
  let (status, _) = msg_act(&h, "in", json!({ "action": "delete_all" })).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
  let (status, _) = msg_act(&h, "old", json!({ "action": "delete_all" })).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
  let (_, m) = msg_act(&h, "mine", json!({ "action": "delete_all" })).await;
  assert_eq!(m["kind"], "revoked");
  assert!(m["body"].is_null());

  // Denunciar: só as recebidas.
  let (status, _) = msg_act(&h, "old", json!({ "action": "report" })).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
  let (status, _) = msg_act(&h, "in", json!({ "action": "report" })).await;
  assert_eq!(status, StatusCode::OK);

  // Apagar para mim: sai da conversa.
  let (status, m) = msg_act(&h, "in", json!({ "action": "delete_me" })).await;
  assert_eq!(status, StatusCode::OK);
  assert!(m.is_null());
  let (_, page) = call(&h, "GET", &format!("/api/chats/{A}/messages"), None).await;
  let ids: Vec<&str> = page["messages"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["id"].as_str().unwrap())
    .collect();
  assert_eq!(ids, vec!["old", "mine"]);

  let sent: Vec<MessageAction> = h
    .wa
    .msg_actions
    .lock()
    .unwrap()
    .iter()
    .map(|(_, a)| *a)
    .collect();
  assert_eq!(
    sent,
    vec![
      MessageAction::Star(true),
      MessageAction::Pin(1),
      MessageAction::Unpin,
      MessageAction::DeleteForAll,
      MessageAction::Report,
      MessageAction::DeleteForMe,
    ]
  );
}

#[tokio::test]
async fn reply_quotes_and_forward_copies() {
  let h = harness();
  let other = "222@s.whatsapp.net";
  seed(&h, vec![incoming("orig", 10, true)]).await;

  let (status, m) = call(
    &h,
    "POST",
    &format!("/api/chats/{A}/send"),
    Some(json!({ "text": "resposta", "reply_to": "orig" })),
  )
  .await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(m["quoted_id"], "orig");
  let quote = h.wa.quotes.lock().unwrap()[0].clone();
  assert_eq!(
    (quote.id.as_str(), quote.text.as_str()),
    ("orig", "oi orig")
  );

  let (status, sent) = call(
    &h,
    "POST",
    &format!("/api/chats/{A}/messages/orig/forward"),
    Some(json!({ "to": [other] })),
  )
  .await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(sent[0]["chat_jid"], other);
  assert_eq!(sent[0]["body"], "oi orig");
  let (_, page) = call(&h, "GET", &format!("/api/chats/{other}/messages"), None).await;
  assert_eq!(page["messages"].as_array().unwrap().len(), 1);

  let (status, _) = call(
    &h,
    "POST",
    &format!("/api/chats/{A}/messages/orig/forward"),
    Some(json!({ "to": ["status@broadcast"] })),
  )
  .await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn first_sync_opens_empty_then_loaded_messages_stay() {
  let h = harness();
  // Sincronização inicial: só a âncora (lida), guardada sem aparecer.
  crate::ingest::apply(
    &h.store,
    crate::wa::WaEvent::HistoryChat {
      meta: crate::model::ChatMeta {
        jid: A.into(),
        ..Default::default()
      },
      last_ts: Some(10),
      messages: vec![incoming("ancora", 10, true)],
      media: vec![],
      on_demand: false,
      hidden_id: Some("ancora".into()),
    },
  )
  .await
  .unwrap();
  let (_, page) = call(&h, "GET", &format!("/api/chats/{A}/messages"), None).await;
  assert!(
    page["messages"].as_array().unwrap().is_empty(),
    "abre vazia"
  );
  assert_eq!(page["has_more"], true, "dá para carregar");

  // "Carregar mensagens": mostra a âncora e pede o resto ao celular a partir dela.
  let (_, out) = call(
    &h,
    "POST",
    &format!("/api/chats/{A}/load-older"),
    Some(json!({})),
  )
  .await;
  assert_eq!(out["messages"].as_array().unwrap().len(), 1);
  assert_eq!(out["requested"], true);
  assert_eq!(
    h.wa.history_requests.lock().unwrap()[0],
    ("ancora".to_string(), 19)
  );

  // Chegam as antigas do celular, já lidas, sem mexer no contador nem na prévia.
  let out = crate::ingest::apply(
    &h.store,
    crate::wa::WaEvent::HistoryChat {
      meta: crate::model::ChatMeta {
        jid: A.into(),
        ..Default::default()
      },
      last_ts: None,
      messages: vec![incoming("velha", 5, true)],
      media: vec![],
      on_demand: true,
      hidden_id: None,
    },
  )
  .await
  .unwrap();
  assert!(out
    .iter()
    .any(|e| matches!(e, ApiEvent::HistoryLoaded { count: 1, .. })));
  let (_, chats) = call(&h, "GET", "/api/chats", None).await;
  assert_eq!(chats[0]["unread_count"], 0);
  assert_eq!(chats[0]["last_msg_preview"], "oi ancora");

  // Reabrindo a conversa: o que já foi carregado continua lá.
  let (_, page) = call(&h, "GET", &format!("/api/chats/{A}/messages"), None).await;
  let ids: Vec<&str> = page["messages"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["id"].as_str().unwrap())
    .collect();
  assert_eq!(ids, vec!["velha", "ancora"]);
}

#[tokio::test]
async fn load_older_uses_stored_messages_first() {
  let h = harness();
  seed(
    &h,
    vec![
      incoming("1", 10, true),
      incoming("2", 20, true),
      incoming("3", 30, false),
    ],
  )
  .await;
  // Antes da não lida há 2 guardadas; pedindo 20, o resto (18) vai ao celular,
  // a partir da mais antiga.
  let (status, out) = call(
    &h,
    "POST",
    &format!("/api/chats/{A}/load-older"),
    Some(json!({ "before": 30 })),
  )
  .await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(out["messages"].as_array().unwrap().len(), 2);
  assert_eq!(out["requested"], true);
  assert_eq!(
    h.wa.history_requests.lock().unwrap()[0],
    ("1".to_string(), 18)
  );
}

#[tokio::test]
async fn load_older_asks_phone_for_empty_person_chat() {
  let h = harness();
  // Contato sem nenhuma mensagem guardada: o pedido parte de agora, sem id.
  let (status, out) = call(
    &h,
    "POST",
    "/api/chats/999@s.whatsapp.net/load-older",
    Some(json!({})),
  )
  .await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(out["requested"], true);
  assert_eq!(
    h.wa.history_requests.lock().unwrap()[0],
    (String::new(), 20)
  );
  // Grupo desconhecido continua sem existir.
  let (status, _) = call(
    &h,
    "POST",
    "/api/chats/999-1@g.us/load-older",
    Some(json!({})),
  )
  .await;
  assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn opens_chat_with_person_or_phone() {
  let h = harness();
  seed(&h, vec![incoming("1", 100, true)]).await;

  // Pessoa com conversa: a conversa dela.
  let (status, body) = call(&h, "GET", &format!("/api/people/{A}/chat"), None).await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(body["jid"], A);
  let (status, _) = call(&h, "GET", "/api/people/123@g.us/chat", None).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);

  // Telefone com WhatsApp: conversa vazia pelo @lid, com o número que o WhatsApp usa.
  let (status, body) = call(&h, "GET", "/api/phones/5511999998888/chat", None).await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(body["jid"], "77@lid");
  assert_eq!(body["phone"], "551199998888");

  // Sem WhatsApp, ou não é número.
  let (status, body) = call(&h, "GET", "/api/phones/5511888887777/chat", None).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
  assert_eq!(body["error"], "esse número não tem WhatsApp");
  let (status, _) = call(&h, "GET", "/api/phones/12ab/chat", None).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn presence_follows_the_app() {
  let h = harness();
  let (code, _) = call(
    &h,
    "POST",
    "/api/presence",
    Some(json!({ "reading": true })),
  )
  .await;
  assert_eq!(code, StatusCode::NO_CONTENT);
  call(
    &h,
    "POST",
    "/api/presence",
    Some(json!({ "reading": false })),
  )
  .await;
  assert_eq!(*h.wa.reading.lock().unwrap(), vec![true, false]);
}

#[tokio::test]
async fn search_finds_messages_and_needs_two_letters() {
  let h = harness();
  seed(&h, vec![incoming("1", 100, true), incoming("2", 200, true)]).await;
  let (status, body) = call(&h, "GET", "/api/search?q=OI%202", None).await;
  assert_eq!(status, StatusCode::OK);
  let ids: Vec<&str> = body["messages"]
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["id"].as_str().unwrap())
    .collect();
  assert_eq!(ids, ["2"]);
  let (status, body) = call(&h, "GET", "/api/search?q=o", None).await;
  assert_eq!(status, StatusCode::OK);
  assert!(body["messages"].as_array().unwrap().is_empty());
  let long = "a".repeat(101);
  let (status, _) = call(&h, "GET", &format!("/api/search?q={long}"), None).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn react_goes_to_whatsapp_then_shows_on_the_message() {
  let h = harness();
  seed(&h, vec![incoming("1", 100, true)]).await;
  let (status, body) = call(
    &h,
    "POST",
    &format!("/api/chats/{A}/messages/1/react"),
    Some(json!({ "emoji": "👍" })),
  )
  .await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(body["reactions"][0]["emoji"], "👍");
  assert_eq!(body["reactions"][0]["sender_jid"], Value::Null);
  let (status, body) = call(
    &h,
    "POST",
    &format!("/api/chats/{A}/messages/1/react"),
    Some(json!({ "emoji": "" })),
  )
  .await;
  assert_eq!(status, StatusCode::OK);
  assert!(
    body.get("reactions").is_none(),
    "sem reação não manda a lista"
  );
  assert_eq!(
    *h.wa.reactions.lock().unwrap(),
    [
      ("1".to_string(), "👍".to_string()),
      ("1".to_string(), String::new())
    ]
  );
  let (status, _) = call(
    &h,
    "POST",
    &format!("/api/chats/{A}/messages/1/react"),
    Some(json!({ "emoji": "oi" })),
  )
  .await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn sends_voice_notes_as_audio() {
  let h = harness();
  let wave = "32".repeat(64);
  let (status, body) = post_file(
    &h,
    &format!("/api/chats/{A}/send-media?voice=true&seconds=3&waveform={wave}"),
    "audio/ogg;codecs=opus",
    b"OggS...",
  )
  .await;
  assert_eq!(status, StatusCode::OK, "{body}");
  assert_eq!(body["kind"], "audio");
  {
    let up = h.wa.uploads.lock().unwrap();
    assert!(up[0].voice);
    assert_eq!(up[0].mimetype, "audio/ogg; codecs=opus");
    assert_eq!(up[0].waveform.as_deref(), Some(&[50u8; 64][..]));
    assert_eq!(up[0].seconds, Some(3));
  }
  // WebM o WhatsApp não toca como voz; forma de onda fora do formato também não passa.
  let (status, _) = post_file(
    &h,
    &format!("/api/chats/{A}/send-media?voice=true"),
    "audio/webm",
    b"x",
  )
  .await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
  let (status, _) = post_file(
    &h,
    &format!("/api/chats/{A}/send-media?voice=true&waveform=zz"),
    "audio/ogg",
    b"x",
  )
  .await;
  assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn watch_asks_whatsapp_for_presence() {
  let h = harness();
  const B: &str = "222@s.whatsapp.net";
  let body = json!({ "jids": [A, B] });
  let (status, _) = call(&h, "POST", "/api/presence/watch", Some(body)).await;
  assert_eq!(status, StatusCode::NO_CONTENT);
  assert_eq!(*h.wa.watched.lock().unwrap(), [A, B]);

  // A lista nova substitui a anterior.
  let body = json!({ "jids": [B] });
  call(&h, "POST", "/api/presence/watch", Some(body)).await;
  assert_eq!(*h.wa.watched.lock().unwrap(), [B]);
}

#[tokio::test]
async fn watch_refuses_bad_jids_and_caps_the_list() {
  let h = harness();
  let body = json!({ "jids": ["sem-arroba"] });
  let (status, _) = call(&h, "POST", "/api/presence/watch", Some(body)).await;
  assert_eq!(status, StatusCode::BAD_REQUEST);

  let many: Vec<String> = (0..100).map(|i| format!("{i}@s.whatsapp.net")).collect();
  let body = json!({ "jids": many });
  call(&h, "POST", "/api/presence/watch", Some(body)).await;
  assert_eq!(h.wa.watched.lock().unwrap().len(), 31);
}

#[tokio::test]
async fn typing_and_presence_reach_the_front_for_known_chats() {
  let h = harness();
  seed(&h, vec![incoming("1", 100, true)]).await;
  let typing = crate::ingest::apply(
    &h.store,
    crate::wa::WaEvent::Typing {
      chat_jid: A.into(),
      sender_jid: A.into(),
      typing: Some(crate::model::Typing::Audio),
    },
  )
  .await
  .unwrap();
  let json = serde_json::to_value(&typing).unwrap();
  assert_eq!(json[0]["type"], "chat.typing");
  assert_eq!(json[0]["data"]["typing"], "audio");
  let unknown = crate::ingest::apply(
    &h.store,
    crate::wa::WaEvent::Presence {
      jid: "999@s.whatsapp.net".into(),
      online: true,
      last_seen: None,
    },
  )
  .await
  .unwrap();
  assert!(
    unknown.is_empty(),
    "conversa que não existe aqui não vai ao front"
  );
}

#[tokio::test]
async fn edits_own_text_within_15_minutes() {
  let h = harness();
  let now = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .unwrap()
    .as_secs() as i64;
  let mine = |id: &str, ts: i64| Message {
    from_me: true,
    sender_jid: None,
    status: Some(crate::model::MsgStatus::Sent),
    ..incoming(id, ts, true)
  };
  seed(
    &h,
    vec![
      mine("novo", now - 60),
      mine("velho", now - 3600),
      incoming("deles", now, true),
    ],
  )
  .await;
  let edit = |id: &str, text: &str| {
    let uri = format!("/api/chats/{A}/messages/{id}/edit");
    let body = json!({ "text": text });
    let h = &h;
    async move { call(h, "POST", &uri, Some(body)).await }
  };
  let (status, body) = edit("novo", "texto certo").await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(body["body"], "texto certo");
  assert_eq!(body["edited"], true);
  assert_eq!(
    *h.wa.edits.lock().unwrap(),
    [("novo".to_string(), "texto certo".to_string())]
  );
  assert_eq!(edit("velho", "x").await.0, StatusCode::BAD_REQUEST);
  assert_eq!(edit("deles", "x").await.0, StatusCode::BAD_REQUEST);
  assert_eq!(edit("novo", "  ").await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn edits_from_the_phone_replace_the_text() {
  let h = harness();
  seed(&h, vec![incoming("1", 100, true)]).await;
  let out = crate::ingest::apply(
    &h.store,
    crate::wa::WaEvent::Edited {
      chat_jid: A.into(),
      id: "1".into(),
      body: "corrigido".into(),
    },
  )
  .await
  .unwrap();
  assert!(
    matches!(&out[0], ApiEvent::MessageUpdated(m) if m.body.as_deref() == Some("corrigido") && m.edited)
  );
}

#[tokio::test]
async fn every_response_has_security_headers() {
  let h = harness();
  for req in [
    Request::get("/healthz").body(Body::empty()).unwrap(),
    Request::get("/api/chats").body(Body::empty()).unwrap(),
  ] {
    let resp = h.app.clone().oneshot(req).await.unwrap();
    let headers = resp.headers();
    let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("script-src 'self';"), "{csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
  }
}

#[tokio::test]
async fn sticker_with_sound_serves_the_sound_and_deletes_it_with_the_message() {
  let h = harness();
  let mut sticker = incoming("fig", 10, true);
  sticker.kind = MessageKind::Sticker;
  seed(&h, vec![sticker, incoming("texto", 20, true)]).await;
  h.store
    .run(|db| {
      let sound = MediaRef {
        direct_path: "/v/t62/som".into(),
        seconds: Some(3),
        ..media_ref(MessageKind::Audio, "audio/ogg; codecs=opus")
      };
      let fig = MediaRef {
        sound: Some(Box::new(sound)),
        ..media_ref(MessageKind::Sticker, "image/webp")
      };
      db.insert_media(A, "fig", &fig)
    })
    .await
    .unwrap();

  let (_, json) = call(&h, "GET", &format!("/api/chats/{A}/messages"), None).await;
  let msgs = json["messages"].as_array().unwrap();
  assert_eq!(msgs[0]["media"]["sound"], true);
  assert_eq!(
    msgs[0]["media"]["mimetype"], "image/webp",
    "a figurinha é a mídia principal"
  );

  let (status, ct, _, body) = get_raw(&h, &format!("/api/chats/{A}/messages/fig/sound")).await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(ct.as_deref(), Some("audio/ogg"));
  assert_eq!(body, b"bytes de /v/t62/som");
  let (status, ..) = get_raw(&h, &format!("/api/chats/{A}/messages/texto/sound")).await;
  assert_eq!(status, StatusCode::NOT_FOUND, "sem som");

  let (status, _) = msg_act(&h, "fig", json!({ "action": "delete_me" })).await;
  assert_eq!(status, StatusCode::OK);
  let left = h
    .store
    .run(|db| db.get_media(A, &crate::store::sound_key("fig")))
    .await
    .unwrap();
  assert!(left.is_none(), "o som sai junto com a mensagem");
}

#[tokio::test]
async fn notice_shows_in_chat_without_counting_as_message() {
  use crate::model::ChatNotice;
  const G: &str = "123-456@g.us";
  let h = harness();
  let notice = |id: &str, ts, what: &ChatNotice, name: Option<&str>| WaEvent::Notice {
    msg: Message::notice(
      id.into(),
      G.into(),
      Some(A.into()),
      ts,
      what,
      vec!["222@s.whatsapp.net".into()],
    ),
    group_name: name.map(Into::into),
  };
  // Conversa que não existe aqui: ignorado.
  let out = crate::ingest::apply(&h.store, notice("n0", 5, &ChatNotice::Picture, None))
    .await
    .unwrap();
  assert!(out.is_empty());

  seed(
    &h,
    vec![Message {
      chat_jid: G.into(),
      ..incoming("1", 10, true)
    }],
  )
  .await;
  let subject = ChatNotice::Subject {
    name: "Nome novo".into(),
  };
  let out = crate::ingest::apply(&h.store, notice("n1", 20, &subject, Some("Nome novo")))
    .await
    .unwrap();
  assert!(
    matches!(out.as_slice(), [ApiEvent::ChatUpdated(c), ApiEvent::MessageNew(m)]
    if c.name.as_deref() == Some("Nome novo") && m.kind == MessageKind::Notice)
  );
  // Entregue de novo na reconexão: não repete, nem volta o nome antigo.
  let again = crate::ingest::apply(&h.store, notice("n1", 20, &subject, Some("Nome novo")))
    .await
    .unwrap();
  assert!(again.is_empty());

  let (_, page) = call(&h, "GET", &format!("/api/chats/{G}/messages"), None).await;
  let last = &page["messages"][1];
  assert_eq!(last["kind"], "notice");
  assert_eq!(last["sender_name"], "+111");
  assert_eq!(last["mentions"][0]["name"], "+222");
  let body: Value = serde_json::from_str(last["body"].as_str().unwrap()).unwrap();
  assert_eq!(body, json!({ "type": "subject", "name": "Nome novo" }));

  // A lista continua com a última mensagem de verdade, sem não lidas.
  let (chat, oldest, found) = h
    .store
    .run(|db| {
      Ok((
        db.get_chat(G)?.unwrap(),
        db.oldest_message(G)?.unwrap(),
        db.search_messages("subject", 10)?,
      ))
    })
    .await
    .unwrap();
  assert_eq!(chat.last_msg_ts, Some(10));
  assert_eq!(chat.last_msg_preview.as_deref(), Some("oi 1"));
  assert_eq!(chat.last_sender.as_deref(), Some("+111"));
  assert_eq!(chat.unread_count, 0);
  assert_eq!(oldest.id, "1");
  assert!(found.is_empty());
}
