//! Implementação de [`WhatsApp`] com a crate `whatsapp-rust` (0.7.0).
//!
//! Único arquivo do projeto que importa tipos da biblioteca.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use tokio::sync::{mpsc, watch, Notify, Semaphore};
use whatsapp_rust::buffa;
use whatsapp_rust::download::{DownloadParams, MediaType};
use whatsapp_rust::http::HttpRequest;
use whatsapp_rust::media::{AudioOptions, DocumentOptions, ImageOptions, VideoOptions};
use whatsapp_rust::prelude::*;
use whatsapp_rust::send::{PinDuration, RevokeType};
use whatsapp_rust::sync_task::MajorSyncTask;
use whatsapp_rust::upload::UploadOptions;
use whatsapp_rust::wacore::appstate::hash::HashState;
use whatsapp_rust::wacore::appstate::patch_decode::WAPatchName;
use whatsapp_rust::wacore::iq::mex_operations::fetch_all_newsletters_metadata;
use whatsapp_rust::wacore::proto_helpers::build_quote_context_with_info;
use whatsapp_rust::wacore::stanza::groups::{GroupNotificationAction, GroupParticipantInfo};
use whatsapp_rust::wacore::store::traits::AppSyncStore;
use whatsapp_rust::wacore::types::events::{GroupUpdate, LazyHistorySync, UnavailableType};
use whatsapp_rust::wacore::types::presence::ReceiptType;
use whatsapp_rust::wacore::types::spam_report::{SpamFlow, SpamReportRequest};
use whatsapp_rust::wacore_binary::jid::JidExt;
use whatsapp_rust::MexRequest;

use super::{qr, OutgoingMedia, Sent, UnreadRef, WaEvent, WhatsApp};
use crate::model::{
  ChatAction, ChatMeta, ChatNotice, ConnState, Contact, MediaRef, Mention, Message, MessageAction,
  MessageKind, MsgStatus, Quote, Reaction, Typing,
};

pub struct WaOptions {
  pub session_db: PathBuf,
}

/// Fotos de perfil buscadas ao mesmo tempo (a lista pede várias de uma vez).
const AVATAR_CONCURRENCY: usize = 4;
/// Sem resposta nesse tempo, desiste (sem isso uma consulta presa segura a fila).
const AVATAR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

pub struct RustWa {
  client: Arc<Client>,
  handle: tokio::sync::Mutex<Option<BotHandle>>,
  state: watch::Receiver<ConnState>,
  avatar_slots: Semaphore,
  /// Mesma sessão que a lib usa (o `SqliteStore` é um handle clonável).
  session: SqliteStore,
  /// QR atual, compartilhado com o [`Translator`].
  qr: Arc<Mutex<Option<String>>>,
  /// Canais assinados (jid → dados), buscados uma vez por execução.
  channels: tokio::sync::Mutex<Option<HashMap<String, Channel>>>,
  presence: Arc<Presence>,
  /// Conversas individuais cujo "online" e "digitando…" estamos acompanhando.
  watching: Arc<tokio::sync::Mutex<Vec<Jid>>>,
}

#[derive(Debug, Clone)]
struct Channel {
  name: String,
  /// Caminho da foto (miniatura) no CDN.
  picture: Option<String>,
}

/// Host das fotos de canal (a lista traz só o caminho).
const CHANNEL_PICTURE_HOST: &str = "https://mmg.whatsapp.net";

/// Conecta (ou pareia, mostrando o QR no terminal) e passa a emitir eventos em `tx`.
pub async fn start(opts: WaOptions, tx: mpsc::Sender<WaEvent>) -> Result<Arc<dyn WhatsApp>> {
  let session = opts.session_db.to_string_lossy().into_owned();
  let store = SqliteStore::new(&session)
    .await
    .map_err(|e| anyhow!("abrindo sessão {session}: {e}"))?;

  let (state_tx, state_rx) = watch::channel(ConnState::Connecting);
  let state_tx = Arc::new(state_tx);
  let qr = Arc::new(Mutex::new(None));
  let presence = Arc::new(Presence::default());
  let ctx = Arc::new(Translator {
    qr: Arc::clone(&qr),
    tx,
    state: state_tx,
    groups_named: Mutex::new(HashSet::new()),
    lids_seen: Mutex::new(HashSet::new()),
    presence: Arc::clone(&presence),
  });

  let session = store.clone();
  let bot = Bot::builder()
    .with_backend(store)
    .on_event(move |event, client| {
      let ctx = Arc::clone(&ctx);
      async move { ctx.handle(&event, &client).await }
    })
    .build()
    .await
    .context("iniciando cliente do WhatsApp")?;

  let client = bot.client();
  let handle = bot.spawn();
  let watching = Arc::new(tokio::sync::Mutex::new(Vec::new()));
  tokio::spawn(Arc::clone(&presence).run(Arc::clone(&client), Arc::clone(&watching)));
  Ok(Arc::new(RustWa {
    client,
    handle: tokio::sync::Mutex::new(Some(handle)),
    state: state_rx,
    avatar_slots: Semaphore::new(AVATAR_CONCURRENCY),
    session,
    qr,
    channels: tokio::sync::Mutex::new(None),
    presence,
    watching,
  }))
}

impl RustWa {
  /// Canais assinados, da memória ou do WhatsApp (uma consulta traz todos).
  async fn channel_map(&self) -> Result<HashMap<String, Channel>> {
    let mut cached = self.channels.lock().await;
    if let Some(map) = cached.as_ref() {
      return Ok(map.clone());
    }
    // A 0.7.0 manda as variáveis vazias e o servidor responde 400; o WhatsApp Web
    // (e a lib a partir da próxima versão) manda estas duas como `false`.
    let vars = fetch_all_newsletters_metadata::Variables {
      fetch_status_metadata: Some(false),
      fetch_wamo_sub: Some(false),
    };
    let response = self
      .client
      .mex()
      .query(MexRequest::new(
        fetch_all_newsletters_metadata::NAME,
        fetch_all_newsletters_metadata::DOC_ID,
        vars,
      ))
      .await
      .map_err(|e| anyhow!("listando canais: {e:?}"))?;
    let list = response
      .data
      .as_ref()
      .and_then(|d| d["xwa2_newsletter_subscribed"].as_array())
      .ok_or_else(|| anyhow!("listando canais: resposta sem a lista"))?;
    let mut map = HashMap::new();
    for item in list {
      let (Some(id), Some(name)) = (
        normalize(item["id"].as_str()),
        item["thread_metadata"]["name"]["text"]
          .as_str()
          .and_then(non_empty),
      ) else {
        continue;
      };
      let thread = &item["thread_metadata"];
      let picture = thread["preview"]["direct_path"]
        .as_str()
        .or(thread["picture"]["direct_path"].as_str())
        .map(str::to_string);
      map.insert(id, Channel { name, picture });
    }
    *cached = Some(map.clone());
    Ok(map)
  }

  /// Nosso jid (o de telefone; o `@lid` se ainda não houver).
  fn own_jid(&self) -> Result<Jid> {
    self
      .client
      .pn()
      .or_else(|| self.client.lid())
      .map(|j| j.to_non_ad())
      .ok_or_else(|| anyhow!("sessão sem jid próprio"))
  }
}

#[async_trait]
impl WhatsApp for RustWa {
  fn state(&self) -> ConnState {
    *self.state.borrow()
  }

  fn pairing_qr(&self) -> Option<String> {
    if self.state() != ConnState::WaitingQr {
      return None;
    }
    self.qr.lock().ok().and_then(|q| q.clone())
  }

  async fn send_text(&self, chat_jid: &str, text: &str, quote: Option<&Quote>) -> Result<Sent> {
    let jid: Jid = chat_jid.parse().map_err(|e| anyhow!("jid inválido: {e}"))?;
    let message = match quote {
      None => wa::Message::text(text),
      Some(q) => {
        // A citação leva o texto da original (não guardamos a mensagem crua).
        let sender = match (&q.sender_jid, q.from_me) {
          (_, true) => self.own_jid()?,
          (Some(s), false) => parse_jid(s)?,
          (None, false) => jid.clone(),
        };
        let context =
          build_quote_context_with_info(&q.id, &sender, &jid, &jid, &wa::Message::text(&q.text));
        wa::Message::text_with_context(text, context)
      }
    };
    let sent = self
      .client
      .send_message(jid, message)
      .await
      .map_err(|e| anyhow!("falha ao enviar: {e}"))?;
    Ok(Sent {
      id: sent.message_id,
      ts: now_secs(),
    })
  }

  async fn edit_text(&self, msg: &Message, text: &str) -> Result<()> {
    let chat = parse_jid(&msg.chat_jid)?;
    let content = wa::Message {
      conversation: Some(text.to_string()),
      ..Default::default()
    };
    self
      .client
      .edit_message(chat, msg.id.clone(), content)
      .await
      .map_err(|e| anyhow!("{e}"))?;
    Ok(())
  }

  async fn message_action(&self, msg: &Message, action: MessageAction) -> Result<()> {
    let chat = parse_jid(&msg.chat_jid)?;
    // Em grupo, quem mandou identifica a mensagem; nas nossas e em conversa
    // individual não vai participante.
    let participant = if (chat.is_group() || chat.is_status_broadcast()) && !msg.from_me {
      msg.sender_jid.as_deref().map(parse_jid).transpose()?
    } else {
      None
    };
    let key = wa::MessageKey {
      remote_jid: Some(chat.to_string()),
      from_me: Some(msg.from_me),
      id: Some(msg.id.clone()),
      participant: participant.as_ref().map(Jid::to_string),
    };
    let actions = self.client.chat_actions();
    match action {
      MessageAction::Star(true) => actions
        .star_message(&chat, participant.as_ref(), &msg.id, msg.from_me)
        .await
        .map_err(|e| anyhow!("{e}")),
      MessageAction::Star(false) => actions
        .unstar_message(&chat, participant.as_ref(), &msg.id, msg.from_me)
        .await
        .map_err(|e| anyhow!("{e}")),
      MessageAction::Pin(days) => {
        let duration = match days {
          1 => PinDuration::Hours24,
          30 => PinDuration::Days30,
          _ => PinDuration::Days7,
        };
        self
          .client
          .pin_message(chat, key, duration)
          .await
          .map_err(|e| anyhow!("{e}"))
      }
      MessageAction::Unpin => self
        .client
        .unpin_message(chat, key)
        .await
        .map_err(|e| anyhow!("{e}")),
      MessageAction::DeleteForMe => actions
        .delete_message_for_me(
          &chat,
          participant.as_ref(),
          &msg.id,
          msg.from_me,
          true,
          Some(msg.ts * 1000),
        )
        .await
        .map_err(|e| anyhow!("{e}")),
      MessageAction::DeleteForAll => self
        .client
        .revoke_message(chat, msg.id.clone(), RevokeType::Sender)
        .await
        .map_err(|e| anyhow!("{e}")),
      MessageAction::Report => {
        let sender = match &msg.sender_jid {
          Some(s) => parse_jid(s)?,
          None => chat.clone(),
        };
        let group = chat.is_group();
        self
          .client
          .send_spam_report(SpamReportRequest {
            message_id: msg.id.clone(),
            message_timestamp: u64::try_from(msg.ts).unwrap_or(0),
            from_jid: Some(if group { chat.clone() } else { sender.clone() }),
            participant_jid: group.then_some(sender),
            group_jid: group.then(|| chat.clone()),
            spam_flow: SpamFlow::MessageMenu,
            ..Default::default()
          })
          .await
          .map(|_| ())
          .map_err(|e| anyhow!("{e}"))
      }
    }
  }

  async fn react(&self, msg: &Message, emoji: &str) -> Result<()> {
    let chat = parse_jid(&msg.chat_jid)?;
    // Em grupo (e status), quem mandou identifica a mensagem.
    let participant = if (chat.is_group() || chat.is_status_broadcast()) && !msg.from_me {
      msg.sender_jid.as_deref().map(parse_jid).transpose()?
    } else {
      None
    };
    let key = wa::MessageKey {
      remote_jid: Some(chat.to_string()),
      from_me: Some(msg.from_me),
      id: Some(msg.id.clone()),
      participant: participant.as_ref().map(Jid::to_string),
    };
    self
      .client
      .send_reaction(chat, key, emoji)
      .await
      .map_err(|e| anyhow!("{e}"))?;
    Ok(())
  }

  async fn forward(&self, to_jid: &str, msg: &Message, media: Option<&MediaRef>) -> Result<Sent> {
    let to = parse_jid(to_jid)?;
    let ctx = || {
      buffa::MessageField::some(wa::ContextInfo {
        is_forwarded: Some(true),
        forwarding_score: Some(1),
        ..Default::default()
      })
    };
    let caption = msg.body.clone();
    let message = match media {
      // Mídia: reaproveita o arquivo que já está no CDN (mesmo caminho e chave).
      Some(m) => match m.kind {
        MessageKind::Image => wa::Message {
          image_message: buffa::MessageField::some(wa::message::ImageMessage {
            direct_path: Some(m.direct_path.clone()),
            media_key: m.media_key.clone(),
            file_sha256: Some(m.file_sha256.clone()),
            file_enc_sha256: m.file_enc_sha256.clone(),
            file_length: Some(m.file_length),
            mimetype: m.mimetype.clone(),
            width: m.width,
            height: m.height,
            caption,
            context_info: ctx(),
            ..Default::default()
          }),
          ..Default::default()
        },
        MessageKind::Video => wa::Message {
          video_message: buffa::MessageField::some(wa::message::VideoMessage {
            direct_path: Some(m.direct_path.clone()),
            media_key: m.media_key.clone(),
            file_sha256: Some(m.file_sha256.clone()),
            file_enc_sha256: m.file_enc_sha256.clone(),
            file_length: Some(m.file_length),
            mimetype: m.mimetype.clone(),
            width: m.width,
            height: m.height,
            seconds: m.seconds,
            caption,
            context_info: ctx(),
            ..Default::default()
          }),
          ..Default::default()
        },
        MessageKind::Audio => wa::Message {
          audio_message: buffa::MessageField::some(wa::message::AudioMessage {
            direct_path: Some(m.direct_path.clone()),
            media_key: m.media_key.clone(),
            file_sha256: Some(m.file_sha256.clone()),
            file_enc_sha256: m.file_enc_sha256.clone(),
            file_length: Some(m.file_length),
            mimetype: m.mimetype.clone(),
            seconds: m.seconds,
            context_info: ctx(),
            ..Default::default()
          }),
          ..Default::default()
        },
        MessageKind::Sticker => wa::Message {
          sticker_message: buffa::MessageField::some(wa::message::StickerMessage {
            direct_path: Some(m.direct_path.clone()),
            media_key: m.media_key.clone(),
            file_sha256: Some(m.file_sha256.clone()),
            file_enc_sha256: m.file_enc_sha256.clone(),
            file_length: Some(m.file_length),
            mimetype: m.mimetype.clone(),
            width: m.width,
            height: m.height,
            context_info: ctx(),
            ..Default::default()
          }),
          ..Default::default()
        },
        _ => wa::Message {
          document_message: buffa::MessageField::some(wa::message::DocumentMessage {
            direct_path: Some(m.direct_path.clone()),
            media_key: m.media_key.clone(),
            file_sha256: Some(m.file_sha256.clone()),
            file_enc_sha256: m.file_enc_sha256.clone(),
            file_length: Some(m.file_length),
            mimetype: m.mimetype.clone(),
            file_name: m.file_name.clone(),
            title: m.file_name.clone(),
            caption: caption.filter(|c| Some(c) != m.file_name.as_ref()),
            context_info: ctx(),
            ..Default::default()
          }),
          ..Default::default()
        },
      },
      None => {
        let text = msg
          .body
          .clone()
          .ok_or_else(|| anyhow!("mensagem sem texto para encaminhar"))?;
        wa::Message::text_with_context(
          text,
          wa::ContextInfo {
            is_forwarded: Some(true),
            forwarding_score: Some(1),
            ..Default::default()
          },
        )
      }
    };
    let sent = self
      .client
      .send_message(to, message)
      .await
      .map_err(|e| anyhow!("falha ao encaminhar: {e}"))?;
    Ok(Sent {
      id: sent.message_id,
      ts: now_secs(),
    })
  }

  async fn request_history(&self, anchor: &Message, count: u32) -> Result<()> {
    let chat = parse_jid(&anchor.chat_jid)?;
    self
      .client
      .fetch_message_history(
        &chat,
        &anchor.id,
        anchor.from_me,
        anchor.ts * 1000,
        i32::try_from(count).unwrap_or(20),
      )
      .await
      .map(|_| ())
      .map_err(|e| anyhow!("pedindo mensagens ao celular: {e}"))
  }

  async fn chat_action(&self, chat_jid: &str, action: ChatAction) -> Result<()> {
    let jid: Jid = chat_jid.parse().map_err(|e| anyhow!("jid inválido: {e}"))?;
    let actions = self.client.chat_actions();
    let res = match action {
      ChatAction::Archive(true) => actions.archive_chat(&jid, None).await,
      ChatAction::Archive(false) => actions.unarchive_chat(&jid, None).await,
      ChatAction::Pin(true) => actions.pin_chat(&jid).await,
      ChatAction::Pin(false) => actions.unpin_chat(&jid).await,
      ChatAction::Mute(None) => actions.mute_chat(&jid).await,
      ChatAction::Mute(Some(until_ms)) => actions.mute_chat_until(&jid, until_ms).await,
      ChatAction::Unmute => actions.unmute_chat(&jid).await,
      ChatAction::MarkUnread => actions.mark_chat_as_read(&jid, false, None).await,
    };
    res.map_err(|e| anyhow!("{e}"))
  }

  async fn mark_read(&self, chat_jid: &str, unread: &[UnreadRef]) -> Result<()> {
    let chat: Jid = chat_jid.parse().map_err(|e| anyhow!("jid inválido: {e}"))?;

    // Recibos de leitura (o contato vê os "tiques azuis"), agrupados por
    // remetente porque em grupo cada recibo leva o `participant`.
    let mut by_sender: Vec<(Option<Jid>, Vec<&str>)> = Vec::new();
    for msg in unread {
      let sender = match &msg.sender_jid {
        Some(s) if chat.is_group() => {
          Some(s.parse::<Jid>().map_err(|e| anyhow!("jid inválido: {e}"))?)
        }
        _ => None,
      };
      match by_sender.iter_mut().find(|(s, _)| *s == sender) {
        Some((_, ids)) => ids.push(&msg.id),
        None => by_sender.push((sender, vec![&msg.id])),
      }
    }
    for (sender, ids) in &by_sender {
      self
        .client
        .mark_as_read(&chat, sender.as_ref(), ids)
        .await?;
    }

    // Sincroniza o estado "lido" com o celular e outros aparelhos.
    self
      .client
      .chat_actions()
      .mark_chat_as_read(&chat, true, None)
      .await
      .map_err(|e| anyhow!("marcando chat como lido: {e}"))?;
    Ok(())
  }

  async fn send_media(&self, chat_jid: &str, out: OutgoingMedia) -> Result<(Sent, MediaRef)> {
    let jid: Jid = chat_jid.parse().map_err(|e| anyhow!("jid inválido: {e}"))?;
    let media_type = match out.kind {
      MessageKind::Image => MediaType::Image,
      MessageKind::Video => MediaType::Video,
      MessageKind::Audio => MediaType::Audio,
      _ => MediaType::Document,
    };
    let up = self
      .client
      .upload(out.bytes, media_type, UploadOptions::default())
      .await
      .map_err(|e| anyhow!("subindo arquivo: {e}"))?;
    let media = MediaRef {
      kind: out.kind,
      direct_path: up.direct_path.clone(),
      media_key: Some(up.media_key.to_vec()),
      file_sha256: up.file_sha256.to_vec(),
      file_enc_sha256: Some(up.file_enc_sha256.to_vec()),
      file_length: up.file_length,
      mimetype: Some(out.mimetype.clone()),
      width: out.width,
      height: out.height,
      seconds: out.seconds,
      file_name: out.file_name.clone(),
      sound: None,
    };
    let mut msg = match out.kind {
      MessageKind::Image => whatsapp_rust::media::image_message(
        up,
        ImageOptions {
          caption: out.caption,
          mimetype: Some(out.mimetype),
          ..Default::default()
        },
      ),
      MessageKind::Video => whatsapp_rust::media::video_message(
        up,
        VideoOptions {
          caption: out.caption,
          mimetype: Some(out.mimetype),
          duration_seconds: out.seconds,
          ..Default::default()
        },
      ),
      MessageKind::Audio => whatsapp_rust::media::audio_message(
        up,
        AudioOptions {
          mimetype: Some(out.mimetype),
          duration_seconds: out.seconds,
          ptt: Some(out.voice),
          waveform: out.waveform,
          ..Default::default()
        },
      ),
      _ => whatsapp_rust::media::document_message(
        up,
        DocumentOptions {
          caption: out.caption,
          mimetype: Some(out.mimetype),
          title: out.file_name.clone(),
          file_name: out.file_name,
          ..Default::default()
        },
      ),
    };
    // Os construtores da lib não preenchem as dimensões; o celular usa para o layout.
    if let Some(img) = msg.image_message.as_option_mut() {
      img.width = out.width;
      img.height = out.height;
    }
    if let Some(vid) = msg.video_message.as_option_mut() {
      vid.width = out.width;
      vid.height = out.height;
    }
    let sent = self
      .client
      .send_message(jid, msg)
      .await
      .map_err(|e| anyhow!("falha ao enviar: {e}"))?;
    Ok((
      Sent {
        id: sent.message_id,
        ts: now_secs(),
      },
      media,
    ))
  }

  async fn download_media(&self, media: &MediaRef) -> Result<Vec<u8>> {
    let params = DownloadParams {
      direct_path: media.direct_path.clone(),
      media_key: media.media_key.clone(),
      file_sha256: media.file_sha256.clone(),
      file_enc_sha256: media.file_enc_sha256.clone(),
      file_length: media.file_length,
      media_type: match media.kind {
        MessageKind::Sticker => MediaType::Sticker,
        MessageKind::Video => MediaType::Video,
        MessageKind::Audio => MediaType::Audio,
        MessageKind::Doc => MediaType::Document,
        _ => MediaType::Image,
      },
    };
    self
      .client
      .download_from_params(&params)
      .await
      .map_err(|e| anyhow!("baixando mídia: {e}"))
  }

  async fn profile_picture(&self, jid: &str, full: bool) -> Result<Option<Vec<u8>>> {
    let jid: Jid = jid.parse().map_err(|e| anyhow!("jid inválido: {e}"))?;
    let _slot = self.avatar_slots.acquire().await?;
    let url = if jid.is_newsletter() {
      let key = jid.to_non_ad_string();
      match self
        .channel_map()
        .await?
        .get(&key)
        .and_then(|c| c.picture.clone())
      {
        Some(path) => format!("{CHANNEL_PICTURE_HOST}{path}"),
        None => return Ok(None),
      }
    } else if jid.is_pn() || jid.is_lid() || jid.is_group() {
      match self
        .client
        .contacts()
        .get_profile_picture_with_timeout(&jid, !full, Some(AVATAR_TIMEOUT))
        .await
        .map_err(|e| anyhow!("buscando foto de perfil: {e}"))?
      {
        Some(pic) => pic.url,
        None => return Ok(None),
      }
    } else {
      // Status não tem foto.
      return Ok(None);
    };
    let resp = tokio::time::timeout(
      AVATAR_TIMEOUT,
      self.client.http_client.execute(HttpRequest::get(url)),
    )
    .await
    .map_err(|_| anyhow!("foto de perfil: tempo esgotado"))?
    .map_err(|e| anyhow!("baixando foto de perfil: {e}"))?;
    if resp.status_code != 200 {
      return Err(anyhow!("foto de perfil: HTTP {}", resp.status_code));
    }
    Ok(Some(resp.body))
  }

  async fn resync_contacts(&self) -> Result<()> {
    // Os contatos ficam na coleção `critical_unblock_low`. A lib só aplica um
    // snapshot mais novo que a versão guardada, então a versão volta a 0 (como
    // num aparelho recém-pareado) e o snapshot inteiro é pedido. Ao aplicá-lo a
    // lib refaz o estado da coleção do zero (ltHash e MACs) e só então grava a
    // versão nova.
    let name = WAPatchName::CriticalUnblockLow;
    self
      .session
      .set_version(name.as_str(), HashState::default())
      .await
      .map_err(|e| anyhow!("zerando a versão dos contatos: {e}"))?;
    self
      .client
      .process_sync_task(MajorSyncTask::AppStateSync {
        name,
        full_sync: true,
      })
      .await;
    Ok(())
  }

  async fn chat_title(&self, jid: &str) -> Result<Option<String>> {
    let jid: Jid = jid.parse().map_err(|e| anyhow!("jid inválido: {e}"))?;
    if jid.is_newsletter() {
      let key = jid.to_non_ad_string();
      return Ok(self.channel_map().await?.get(&key).map(|c| c.name.clone()));
    }
    chat_title(&self.client, &jid).await
  }

  async fn channels(&self) -> Result<Vec<(String, String)>> {
    Ok(
      self
        .channel_map()
        .await?
        .into_iter()
        .map(|(jid, c)| (jid, c.name))
        .collect(),
    )
  }

  async fn groups(&self) -> Result<Vec<(String, String)>> {
    let groups = self
      .client
      .groups()
      .get_participating()
      .await
      .map_err(|e| anyhow!("listando os grupos: {e}"))?;
    Ok(
      groups
        .into_values()
        .filter(|g| !g.is_parent_group)
        .map(|g| (g.id.to_string(), g.subject))
        .collect(),
    )
  }

  async fn phone_for_lid(&self, lid_jid: &str) -> Result<Option<String>> {
    let jid: Jid = lid_jid.parse().map_err(|e| anyhow!("jid inválido: {e}"))?;
    Ok(
      self
        .client
        .get_lid_pn_entry(&jid)
        .await?
        .map(|e| pn_jid(&e.phone_number)),
    )
  }

  async fn lookup_phone(&self, digits: &str) -> Result<Option<(String, Option<String>)>> {
    let found = self
      .client
      .contacts()
      .is_on_whatsapp(&[Jid::pn(digits)])
      .await
      .map_err(|e| anyhow!("consultando o número: {e}"))?;
    let Some(r) = found.into_iter().find(|r| r.is_registered) else {
      return Ok(None);
    };
    // Às vezes o servidor responde pelo `@lid`, com o telefone em `pn_jid`.
    let (pn, lid) = if r.jid.is_lid() {
      let pn = r
        .pn_jid
        .map_or_else(|| pn_jid(digits), |j| j.to_non_ad_string());
      (pn, Some(r.jid.to_non_ad_string()))
    } else {
      (
        r.jid.to_non_ad_string(),
        r.lid.map(|j| j.to_non_ad_string()),
      )
    };
    Ok(Some((pn, lid)))
  }

  async fn watch_presence(&self, chat_jids: &[String]) -> Result<()> {
    let mut wanted: Vec<Jid> = Vec::with_capacity(chat_jids.len());
    for jid in chat_jids {
      let jid = parse_jid(jid)?;
      let person = !(jid.is_group() || jid.is_status_broadcast() || jid.is_newsletter());
      if person && !wanted.contains(&jid) {
        wanted.push(jid);
      }
    }
    let presence = self.client.presence();
    let mut watching = self.watching.lock().await;
    for old in watching.iter().filter(|old| !wanted.contains(old)) {
      if let Err(e) = presence.unsubscribe(old).await {
        tracing::debug!(error = %e, "falha ao deixar de acompanhar presença");
      }
    }
    let new: Vec<Jid> = wanted
      .iter()
      .filter(|jid| !watching.contains(jid))
      .cloned()
      .collect();
    *watching = wanted;
    drop(watching);
    subscribe_all(&self.client, new).await;
    Ok(())
  }

  fn set_reading(&self, reading: bool) {
    self.presence.set_reading(reading);
  }

  async fn shutdown(&self) {
    if let Some(handle) = self.handle.lock().await.take() {
      handle.shutdown().await;
    }
  }
}

/// Quanto tempo um aviso de leitura do app vale sem ser renovado.
const READING_TTL: Duration = Duration::from_secs(45);

/// Decide quando o aparelho aparece online para o WhatsApp.
///
/// Enquanto um aparelho conectado aparece online, o WhatsApp entrega as
/// notificações ao celular sem som nem vibração (de todas as conversas), como se
/// a pessoa já estivesse lendo em outro lugar. O servidor fica ligado o tempo
/// todo, então só fica online enquanto o app avisa que alguém está lendo uma
/// conversa nele. O aviso expira sozinho se o app sumir sem se despedir.
#[derive(Default)]
struct Presence {
  /// Até quando alguém conta como lendo no app.
  reading_until: Mutex<Option<Instant>>,
  /// O que o WhatsApp sabe agora; `None` quando não se sabe (força o envio).
  announced: Mutex<Option<bool>>,
  wake: Notify,
}

impl Presence {
  fn set_reading(&self, reading: bool) {
    *lock(&self.reading_until) = reading.then(|| Instant::now() + READING_TTL);
    self.wake.notify_one();
  }

  /// A biblioteca se anuncia online sozinha ao conectar e ao receber o próprio
  /// nome, às vezes logo depois do evento; confere de novo em alguns segundos.
  fn library_announced(self: &Arc<Self>) {
    *lock(&self.announced) = None;
    self.wake.notify_one();
    let me = Arc::clone(self);
    tokio::spawn(async move {
      tokio::time::sleep(Duration::from_secs(3)).await;
      *lock(&me.announced) = None;
      me.wake.notify_one();
    });
  }

  async fn run(self: Arc<Self>, client: Arc<Client>, watching: Arc<tokio::sync::Mutex<Vec<Jid>>>) {
    loop {
      let want = lock(&self.reading_until).is_some_and(|t| t > Instant::now());
      let known = *lock(&self.announced);
      if known != Some(want) && client.is_connected() {
        let res = if want {
          client.presence().set_available().await
        } else {
          client.presence().set_unavailable().await
        };
        match res {
          Ok(()) => {
            // Em info: online é o que deixa o celular sem vibrar, então dá para conferir no log
            // quando e por quanto tempo isso aconteceu (só muda ao abrir/sair de uma conversa).
            tracing::info!(online = want, "presença enviada ao WhatsApp");
            *lock(&self.announced) = Some(want);
            // A conversa é aberta antes de o aviso de leitura chegar aqui, e o pedido feito
            // enquanto offline pode não valer: pede de novo a cada vez que fica online.
            if want {
              let jids = watching.lock().await.clone();
              subscribe_all(&client, jids).await;
            }
          }
          Err(e) => tracing::debug!(error = ?e, "não foi possível enviar a presença"),
        }
      }
      tokio::select! {
        () = self.wake.notified() => {}
        () = tokio::time::sleep(Duration::from_secs(5)) => {}
      }
    }
  }
}

/// Intervalo entre pedidos de presença, para não mandar a lista toda de uma vez.
const SUBSCRIBE_GAP: Duration = Duration::from_millis(100);

/// Pede a presença de cada conversa; uma falha não impede as outras.
async fn subscribe_all(client: &Client, jids: Vec<Jid>) {
  for jid in jids {
    if let Err(e) = client.presence().subscribe(jid).await {
      tracing::debug!(error = %e, "falha ao acompanhar presença");
    }
    tokio::time::sleep(SUBSCRIBE_GAP).await;
  }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
  m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Converte eventos da biblioteca em [`WaEvent`].
struct Translator {
  /// Último QR de pareamento (para a interface); some ao parear.
  qr: Arc<Mutex<Option<String>>>,
  tx: mpsc::Sender<WaEvent>,
  state: Arc<watch::Sender<ConnState>>,
  /// Grupos cujo nome já foi buscado nesta execução.
  groups_named: Mutex<HashSet<String>>,
  /// `@lid` cujo telefone já foi procurado nesta execução.
  lids_seen: Mutex<HashSet<String>>,
  presence: Arc<Presence>,
}

impl Translator {
  async fn handle(&self, event: &Event, client: &Arc<Client>) {
    // `Debug` de `Event` imprime só o nome da variante, sem conteúdo.
    tracing::debug!(event = ?event, "evento do WhatsApp");

    match event {
      Event::Connected(_) => {
        self.set_qr(None);
        let jids = [client.pn(), client.lid()]
          .into_iter()
          .flatten()
          .map(|j| j.to_non_ad_string())
          .collect();
        self.send(WaEvent::Me { jids }).await;
        self.set_state(ConnState::Connected).await;
        self.presence.library_announced();
      }
      // A biblioteca também se anuncia online ao receber o próprio nome.
      Event::SelfPushNameUpdated(_) => self.presence.library_announced(),
      Event::Disconnected(_) | Event::StreamError(_) | Event::ConnectFailure(_) => {
        self.set_state(ConnState::Disconnected).await
      }
      Event::LoggedOut(_) => {
        tracing::warn!("sessão encerrada pelo WhatsApp: é preciso parear de novo");
        self.set_state(ConnState::LoggedOut).await
      }
      Event::PairingQrCode(qr) => {
        self.set_qr(Some(qr.code.to_string()));
        self.set_state(ConnState::WaitingQr).await;
        match qr::render(&qr.code) {
          Some(art) => {
            // stderr: o QR é para o humano no terminal, não para os logs.
            #[allow(clippy::print_stderr)]
            {
              eprintln!(
                "\nEscaneie no celular: WhatsApp > Aparelhos conectados > Conectar aparelho\n"
              );
              eprintln!("{art}\n");
            }
          }
          None => tracing::error!("não foi possível gerar o QR code"),
        }
      }
      Event::PairSuccess(_) => {
        self.set_qr(None);
        tracing::info!("pareamento concluído")
      }
      Event::Messages(batch) => {
        for inbound in batch.iter() {
          if let Some(msg) = message_notice(&inbound.message, &inbound.info) {
            self
              .send(WaEvent::Notice {
                msg,
                group_name: None,
              })
              .await;
          }
          // Apagar para todos e fixar chegam como mensagens de controle.
          if let Some(ev) = control_event(&inbound.message, &inbound.info) {
            self.send(ev).await;
            continue;
          }
          if let Some((msg, media)) = convert_live(&inbound.message, &inbound.info) {
            let src = &inbound.info.source;
            self.ensure_group_name(client, &src.chat).await;
            if !msg.from_me {
              if let (Some(jid), Some(name)) =
                (&msg.sender_jid, clean_name(&inbound.info.push_name))
              {
                self
                  .send(WaEvent::Contact(Contact {
                    jid: jid.clone(),
                    push_name: Some(name),
                    ..Default::default()
                  }))
                  .await;
              }
              self
                .learn_lid(client, &src.sender, src.sender_alt.as_ref())
                .await;
            }
            if !src.is_group {
              let alt = if msg.from_me {
                src.recipient_alt.as_ref()
              } else {
                src.sender_alt.as_ref()
              };
              self.learn_lid(client, &src.chat, alt).await;
            }
            self
              .send(WaEvent::Message {
                msg,
                media: media.map(Box::new),
              })
              .await;
          }
        }
      }
      // Visualização única chega a aparelhos conectados só como aviso, sem conteúdo
      // (nem chave de mídia): registra a mensagem para a conversa mostrar o aviso.
      Event::UndecryptableMessage(u) if u.unavailable_type == UnavailableType::ViewOnce => {
        let src = &u.info.source;
        self
          .send(WaEvent::Message {
            msg: Message {
              id: u.info.id.to_string(),
              chat_jid: src.chat.to_non_ad_string(),
              sender_jid: Some(src.sender.to_non_ad_string()),
              sender_name: None,
              from_me: src.is_from_me,
              ts: u.info.timestamp.timestamp(),
              kind: MessageKind::ViewOnce,
              body: None,
              quoted_id: None,
              status: src.is_from_me.then_some(MsgStatus::Sent),
              is_read: src.is_from_me,
              media: None,
              edited: false,
              starred: false,
              pinned: false,
              mentions: vec![],
              reactions: vec![],
            },
            media: None,
          })
          .await;
      }
      Event::Receipt(r) => {
        let ids: Vec<String> = r.message_ids.iter().map(|id| id.to_string()).collect();
        let chat_jid = r.source.chat.to_non_ad_string();
        let status = match r.r#type {
          ReceiptType::Delivered => Some(MsgStatus::Delivered),
          ReceiptType::Read | ReceiptType::Played => Some(MsgStatus::Read),
          ReceiptType::ReadSelf | ReceiptType::PlayedSelf => {
            // Em conversa individual o recibo vem do nosso próprio jid, com a conversa no
            // atributo `recipient`, que a whatsapp-rust 0.7 não repassa.
            self.send(WaEvent::ReadElsewhere { ids }).await;
            return;
          }
          _ => None,
        };
        if let Some(status) = status {
          self
            .send(WaEvent::Status {
              chat_jid,
              ids,
              status,
            })
            .await;
        }
      }
      Event::MarkChatAsReadUpdate(u) => {
        if let Some(read) = u.action.read {
          self
            .send(WaEvent::ChatRead {
              chat_jid: u.jid.to_non_ad_string(),
              read,
            })
            .await;
        }
      }
      Event::DeleteChatUpdate(u) => {
        let jid = u.jid.to_non_ad_string();
        tracing::info!(kind = jid_kind(&jid), "conversa apagada no celular");
        self
          .send(WaEvent::ChatCleared {
            chat_jid: jid,
            upto: range_upto(u.action.message_range.as_option(), u.timestamp.timestamp()),
            clear: false,
            keep_starred: false,
          })
          .await
      }
      Event::ClearChatUpdate(u) => {
        let jid = u.jid.to_non_ad_string();
        tracing::info!(kind = jid_kind(&jid), "conversa limpa no celular");
        self
          .send(WaEvent::ChatCleared {
            chat_jid: jid,
            upto: range_upto(u.action.message_range.as_option(), u.timestamp.timestamp()),
            clear: true,
            keep_starred: !u.delete_starred,
          })
          .await
      }
      Event::ArchiveUpdate(u) => {
        let jid = u.jid.to_non_ad_string();
        tracing::info!(
          kind = jid_kind(&jid),
          archived = ?u.action.archived,
          full_sync = u.from_full_sync,
          "arquivamento vindo do celular"
        );
        if let Some(archived) = u.action.archived {
          self
            .send(WaEvent::PhoneArchive {
              chat_jid: jid,
              archived,
            })
            .await
        }
      }
      Event::MuteUpdate(u) => {
        let until = if u.action.muted == Some(true) {
          u.action.mute_end_timestamp.unwrap_or(-1)
        } else {
          0
        };
        self
          .send(WaEvent::ChatMeta(ChatMeta {
            jid: u.jid.to_non_ad_string(),
            muted_until: Some(until),
            ..Default::default()
          }))
          .await
      }
      Event::StarUpdate(u) => {
        self
          .send(WaEvent::Starred {
            chat_jid: u.chat_jid.to_non_ad_string(),
            id: u.message_id.clone(),
            starred: u.action.starred.unwrap_or(false),
          })
          .await
      }
      Event::DeleteMessageForMeUpdate(u) => {
        self
          .send(WaEvent::DeletedForMe {
            chat_jid: u.chat_jid.to_non_ad_string(),
            id: u.message_id.clone(),
          })
          .await
      }
      Event::PinUpdate(u) => {
        self
          .send(WaEvent::ChatMeta(ChatMeta {
            jid: u.jid.to_non_ad_string(),
            pinned: u.action.pinned,
            ..Default::default()
          }))
          .await
      }
      Event::ContactUpdate(u) => {
        let jid = u.jid.to_non_ad_string();
        let contact_name = u
          .action
          .full_name
          .as_deref()
          .or(u.action.first_name.as_deref())
          .and_then(clean_name);
        if contact_name.is_some() {
          self
            .send(WaEvent::Contact(Contact {
              jid: jid.clone(),
              contact_name,
              ..Default::default()
            }))
            .await;
        }
        let lid = if u.jid.is_lid() {
          Some(jid.clone())
        } else {
          normalize(u.action.lid_jid.as_deref())
        };
        let pn = if u.jid.is_pn() {
          Some(jid)
        } else {
          normalize(u.action.pn_jid.as_deref())
        };
        if let (Some(lid), Some(pn)) = (lid, pn) {
          self.send(WaEvent::LidMap { lid, pn }).await;
        }
      }
      Event::HistorySync(lazy) => self.handle_history(lazy).await,
      // Foto de grupo (a de uma pessoa não aparece na conversa, como no WhatsApp).
      Event::PictureUpdate(u) if u.jid.is_group() => {
        let ts = u.timestamp.timestamp();
        let notice = if u.removed {
          ChatNotice::PictureRemoved
        } else {
          ChatNotice::Picture
        };
        let msg = Message::notice(
          format!("n-foto-{ts}"),
          u.jid.to_non_ad_string(),
          u.author.as_ref().map(Jid::to_non_ad_string),
          ts,
          &notice,
          vec![],
        );
        self
          .send(WaEvent::Notice {
            msg,
            group_name: None,
          })
          .await;
      }
      Event::GroupUpdate(u) => self.handle_group_update(u, client).await,
      Event::ChatPresence(u) => {
        use whatsapp_rust::wacore::types::presence::{ChatPresence, ChatPresenceMedia};
        if u.source.is_from_me {
          return;
        }
        let typing = match (u.state, u.media) {
          (ChatPresence::Composing, ChatPresenceMedia::Audio) => Some(Typing::Audio),
          (ChatPresence::Composing, _) => Some(Typing::Text),
          (ChatPresence::Paused, _) => None,
        };
        self
          .send(WaEvent::Typing {
            chat_jid: u.source.chat.to_non_ad_string(),
            sender_jid: u.source.sender.to_non_ad_string(),
            typing,
          })
          .await
      }
      Event::Presence(p) => {
        self
          .send(WaEvent::Presence {
            jid: p.from.to_non_ad_string(),
            online: !p.unavailable,
            last_seen: p.last_seen.map(|t| t.timestamp()),
          })
          .await
      }
      _ => {}
    }
  }

  async fn handle_history(&self, lazy: &LazyHistorySync) {
    use wa::history_sync::HistorySyncType;
    let sync_type = lazy.sync_type();
    // A sincronização inicial e a recente, e as respostas a "carregar mensagens"
    // (sob demanda). O histórico completo (FULL) fica fora, por desenho do app.
    let wanted = [
      HistorySyncType::INITIAL_BOOTSTRAP as i32,
      HistorySyncType::RECENT as i32,
      HistorySyncType::PUSH_NAME as i32,
      HistorySyncType::ON_DEMAND as i32,
    ];
    let on_demand = sync_type == HistorySyncType::ON_DEMAND as i32;
    if !wanted.contains(&sync_type) {
      tracing::debug!(sync_type, "pacote de histórico ignorado");
      return;
    }
    let Some(hs) = lazy.get() else {
      tracing::warn!(sync_type, "pacote de histórico ilegível");
      return;
    };
    tracing::info!(
      sync_type,
      conversations = hs.conversations.len(),
      pushnames = hs.pushnames.len(),
      "pacote de histórico recebido"
    );

    for conv in &hs.conversations {
      for ev in conversation_people(conv) {
        self.send(ev).await;
      }
      if let Some(ev) = convert_conversation(conv, on_demand) {
        self.send(ev).await;
      }
    }
    for pn in &hs.pushnames {
      if let (Some(jid), Some(name)) = (
        normalize(pn.id.as_deref()),
        pn.pushname.as_deref().and_then(clean_name),
      ) {
        self
          .send(WaEvent::Contact(Contact {
            jid,
            push_name: Some(name),
            ..Default::default()
          }))
          .await;
      }
    }
  }

  /// Liga um `@lid` ao telefone, uma vez por execução: pelo `alt` da mensagem
  /// ou, sem ele, pelo que a sessão já aprendeu.
  async fn learn_lid(&self, client: &Arc<Client>, jid: &Jid, alt: Option<&Jid>) {
    if !jid.is_lid() {
      return;
    }
    let lid = jid.to_non_ad_string();
    {
      let Ok(mut seen) = self.lids_seen.lock() else {
        return;
      };
      if !seen.insert(lid.clone()) {
        return;
      }
    }
    let pn = match alt.filter(|a| a.is_pn()) {
      Some(alt) => Some(alt.to_non_ad_string()),
      None => match client.get_lid_pn_entry(jid).await {
        Ok(entry) => entry.map(|e| pn_jid(&e.phone_number)),
        Err(e) => {
          tracing::debug!(error = %e, "falha ao buscar telefone do lid");
          None
        }
      },
    };
    if let Some(pn) = pn {
      self.send(WaEvent::LidMap { lid, pn }).await;
    }
  }

  /// Mudança num grupo (quem entrou ou saiu, nome, permissões…): vira um aviso na conversa.
  async fn handle_group_update(&self, u: &GroupUpdate, client: &Arc<Client>) {
    let Some((notice, people)) = group_notice(u) else {
      return;
    };
    // Os jids vêm como `@lid`; com o telefone ao lado dá para mostrar o nome da agenda.
    if let Some(author) = &u.participant {
      if let Some(name) = u.notify.as_deref().and_then(clean_name) {
        self
          .send(WaEvent::Contact(Contact {
            jid: author.to_non_ad_string(),
            push_name: Some(name),
            ..Default::default()
          }))
          .await;
      }
      self
        .learn_lid(client, author, u.participant_pn.as_ref())
        .await;
    }
    for p in people {
      self
        .learn_lid(client, &p.jid, p.phone_number.as_ref())
        .await;
    }
    let chat_jid = u.group_jid.to_non_ad_string();
    let ts = u.timestamp.timestamp();
    let source = u
      .notification_id
      .clone()
      .unwrap_or_else(|| format!("{ts}-{}", u.action.tag_name()));
    let group_name = match &notice {
      ChatNotice::Subject { name } => non_empty(name),
      _ => None,
    };
    let msg = Message::notice(
      format!("n-{source}-{}", u.action_index),
      chat_jid.clone(),
      u.participant.as_ref().map(Jid::to_non_ad_string),
      ts,
      &notice,
      people.iter().map(|p| p.jid.to_non_ad_string()).collect(),
    );
    let ev = WaEvent::Notice { msg, group_name };
    let entering = matches!(
      notice,
      ChatNotice::Created | ChatNotice::Added | ChatNotice::Joined
    );
    let unseen = entering
      && self
        .groups_named
        .lock()
        .is_ok_and(|mut seen| seen.insert(chat_jid.clone()));
    if !unseen {
      return self.send(ev).await;
    }
    // Podem ter acabado de nos colocar no grupo: cria a conversa antes do aviso. Em outra
    // tarefa, porque a consulta espera uma resposta que chega por este mesmo fluxo.
    let client = Arc::clone(client);
    let group = u.group_jid.clone();
    let tx = self.tx.clone();
    tokio::spawn(async move {
      match client.groups().get_metadata(&group).await {
        // Comunidade (o grupo-pai) não recebe mensagens: não vira conversa.
        Ok(meta) if !meta.is_parent_group => {
          let _ = tx
            .send(WaEvent::ChatMeta(ChatMeta {
              jid: chat_jid,
              name: non_empty(&meta.subject),
              is_group: true,
              ..Default::default()
            }))
            .await;
        }
        Ok(_) => {}
        Err(e) => tracing::debug!(error = %e, "falha ao buscar o grupo do aviso"),
      }
      let _ = tx.send(ev).await;
    });
  }

  /// Busca o nome do grupo uma vez por execução.
  async fn ensure_group_name(&self, client: &Arc<Client>, chat: &Jid) {
    if !chat.is_group() {
      return;
    }
    let key = chat.to_non_ad_string();
    {
      let Ok(mut seen) = self.groups_named.lock() else {
        return;
      };
      if !seen.insert(key.clone()) {
        return;
      }
    }
    let client = Arc::clone(client);
    let chat = chat.clone();
    let tx = self.tx.clone();
    tokio::spawn(async move {
      match chat_title(&client, &chat).await {
        Ok(name) => {
          let _ = tx
            .send(WaEvent::ChatMeta(ChatMeta {
              jid: key,
              name,
              is_group: true,
              ..Default::default()
            }))
            .await;
        }
        Err(e) => tracing::debug!(error = %e, "falha ao buscar nome do grupo"),
      }
    });
  }

  fn set_qr(&self, code: Option<String>) {
    if let Ok(mut q) = self.qr.lock() {
      *q = code;
    }
  }

  async fn set_state(&self, state: ConnState) {
    if *self.state.borrow() != state {
      tracing::info!(?state, "estado da conexão");
      self.state.send_replace(state);
      self.send(WaEvent::Connection(state)).await;
    }
  }

  async fn send(&self, ev: WaEvent) {
    if self.tx.send(ev).await.is_err() {
      tracing::warn!("canal de eventos fechado");
    }
  }
}

/// Assunto do grupo (consulta ao WhatsApp). Canais vêm de [`RustWa::channel_map`].
async fn chat_title(client: &Client, jid: &Jid) -> Result<Option<String>> {
  if !jid.is_group() {
    return Ok(None);
  }
  let meta = client
    .groups()
    .get_metadata(jid)
    .await
    .map_err(|e| anyhow!("{e}"))?;
  Ok(non_empty(&meta.subject))
}

/// Fixação padrão quando a mensagem não diz a duração (a do WhatsApp).
const DEFAULT_PIN_SECS: i64 = 7 * 24 * 3600;

/// O aviso de uma mudança no grupo e as pessoas afetadas; `None` para o que não aparece.
///
/// Ficam de fora `Modify` (também é a migração de telefone para `@lid`, que não interessa a
/// ninguém) e o que é só de comunidades e moderação.
fn group_notice(u: &GroupUpdate) -> Option<(ChatNotice, &[GroupParticipantInfo])> {
  use GroupNotificationAction as A;
  // Sem autor, ou sendo a própria pessoa: ela entrou ou saiu sozinha.
  let by_self = |people: &[GroupParticipantInfo]| {
    let Some(author) = &u.participant else {
      return true;
    };
    let authors = [Some(author), u.participant_pn.as_ref()];
    people.iter().all(|p| {
      [Some(&p.jid), p.phone_number.as_ref(), p.lid.as_ref()]
        .into_iter()
        .flatten()
        .any(|j| {
          authors
            .into_iter()
            .flatten()
            .any(|a| a.to_non_ad_string() == j.to_non_ad_string())
        })
    })
  };
  let notice = match &u.action {
    A::Add {
      participants,
      reason,
    } => {
      let joined = reason.as_deref() == Some("invite") || by_self(participants);
      let notice = if joined {
        ChatNotice::Joined
      } else {
        ChatNotice::Added
      };
      return (!participants.is_empty()).then_some((notice, participants));
    }
    A::Remove { participants, .. } => {
      let notice = if by_self(participants) {
        ChatNotice::Left
      } else {
        ChatNotice::Removed
      };
      return (!participants.is_empty()).then_some((notice, participants));
    }
    A::Promote { participants } => {
      return (!participants.is_empty()).then_some((ChatNotice::Promoted, participants));
    }
    A::Demote { participants } => {
      return (!participants.is_empty()).then_some((ChatNotice::Demoted, participants));
    }
    A::Subject { subject, .. } => ChatNotice::Subject {
      name: subject.clone(),
    },
    A::Description { description, .. } => match description {
      Some(_) => ChatNotice::Description,
      None => ChatNotice::DescriptionRemoved,
    },
    A::Locked { .. } => ChatNotice::Locked { on: true },
    A::Unlocked => ChatNotice::Locked { on: false },
    A::Announce => ChatNotice::AdminsOnly { on: true },
    A::NotAnnounce => ChatNotice::AdminsOnly { on: false },
    A::Ephemeral { expiration, .. } => ChatNotice::Ephemeral {
      seconds: *expiration,
    },
    A::MembershipApprovalMode { enabled } => ChatNotice::Approval { on: *enabled },
    A::MemberAddMode { mode } => ChatNotice::MembersAdd {
      on: mode == "all_member_add",
    },
    A::RevokeInvite => ChatNotice::InviteReset,
    A::Create { .. } => ChatNotice::Created,
    _ => return None,
  };
  Some((notice, &[]))
}

/// Avisos que chegam como mensagem: alguém fixou uma mensagem ou mudou as temporárias (em
/// grupos estas vêm como [`GroupUpdate`]).
fn message_notice(message: &wa::Message, info: &MessageInfo) -> Option<Message> {
  use wa::message::{pin_in_chat_message::Type as Pin, protocol_message::Type as Protocol};
  let m = message.get_base_message();
  let src = &info.source;
  let notice = if let Some(pin) = m.pin_in_chat_message.as_option() {
    (pin.r#type == Some(Pin::PIN_FOR_ALL)).then_some(ChatNotice::MessagePinned)?
  } else {
    let p = m.protocol_message.as_option()?;
    (p.r#type == Some(Protocol::EPHEMERAL_SETTING) && !src.is_group).then(|| {
      ChatNotice::Ephemeral {
        seconds: p.ephemeral_expiration.unwrap_or(0),
      }
    })?
  };
  Some(Message::notice(
    info.id.to_string(),
    src.chat.to_non_ad_string(),
    Some(src.sender.to_non_ad_string()),
    info.timestamp.timestamp(),
    &notice,
    vec![],
  ))
}

/// Apagar para todos, reagir, editar e fixar/desafixar mensagem.
fn control_event(message: &wa::Message, info: &MessageInfo) -> Option<WaEvent> {
  let m = message.get_base_message();
  let chat_jid = info.source.chat.to_non_ad_string();
  if let Some(p) = m.protocol_message.as_option() {
    use wa::message::protocol_message::Type;
    if p.r#type == Some(Type::REVOKE) {
      let id = p.key.as_option()?.id.clone()?;
      return Some(WaEvent::Revoked { chat_jid, id });
    }
    if p.r#type == Some(Type::MESSAGE_EDIT) {
      let id = p.key.as_option()?.id.clone()?;
      let edited = p.edited_message.as_option()?;
      let body = edited
        .text_content()
        .or_else(|| edited.get_caption())?
        .to_string();
      return Some(WaEvent::Edited { chat_jid, id, body });
    }
    return None;
  }
  if let Some(r) = m.reaction_message.as_option() {
    let msg_id = r.key.as_option()?.id.clone()?;
    let src = &info.source;
    return Some(WaEvent::Reaction {
      chat_jid,
      msg_id,
      sender_jid: (!src.is_from_me).then(|| src.sender.to_non_ad_string()),
      emoji: r.text.clone().unwrap_or_default(),
      ts_ms: r
        .sender_timestamp_ms
        .unwrap_or_else(|| info.timestamp.timestamp_millis()),
    });
  }
  if let Some(pin) = m.pin_in_chat_message.as_option() {
    use wa::message::pin_in_chat_message::Type;
    let id = pin.key.as_option()?.id.clone()?;
    let until_ms = match pin.r#type {
      Some(Type::PIN_FOR_ALL) => {
        let secs = message
          .message_context_info
          .as_option()
          .and_then(|c| c.message_add_on_duration_in_secs)
          .map_or(DEFAULT_PIN_SECS, i64::from);
        Some((now_secs() + secs) * 1000)
      }
      _ => None,
    };
    return Some(WaEvent::Pinned {
      chat_jid,
      id,
      until_ms,
    });
  }
  None
}

fn convert_live(message: &wa::Message, info: &MessageInfo) -> Option<(Message, Option<MediaRef>)> {
  let Classified {
    kind,
    body,
    quoted_id,
    media,
    mentions,
  } = classify(message)?;
  let src = &info.source;
  let msg = Message {
    id: info.id.to_string(),
    chat_jid: src.chat.to_non_ad_string(),
    sender_jid: Some(src.sender.to_non_ad_string()),
    sender_name: None,
    from_me: src.is_from_me,
    ts: info.timestamp.timestamp(),
    kind,
    body,
    quoted_id,
    status: src.is_from_me.then_some(MsgStatus::Sent),
    // Mensagens nossas (enviadas de outro aparelho) já nascem lidas.
    is_read: src.is_from_me,
    media: media.as_ref().map(MediaRef::info),
    edited: false,
    starred: false,
    pinned: false,
    mentions,
    reactions: vec![],
  };
  Some((msg, media))
}

/// Conversa do histórico. Na sincronização inicial guarda só as não lidas e a mais nova
/// (ponto de partida para pedir as anteriores ao celular); sob demanda, tudo o que veio.
fn convert_conversation(conv: &wa::Conversation, on_demand: bool) -> Option<WaEvent> {
  let jid: Jid = conv.id.parse().ok()?;
  if jid.is_status_broadcast() || jid.is_newsletter() {
    return None;
  }
  let chat_jid = jid.to_non_ad_string();
  let unread = conv.unread_count.unwrap_or(0);
  let marked_unread = conv.marked_as_unread.unwrap_or(false);

  let mut converted: Vec<(Message, Option<MediaRef>)> = conv
    .messages
    .iter()
    .filter_map(|hm| hm.message.as_option())
    .filter_map(|wmi| convert_history_msg(wmi, &chat_jid, jid.is_group()))
    .collect();
  converted.sort_by_key(|(m, _)| std::cmp::Reverse(m.ts));

  if on_demand {
    // Mensagens antigas pedidas pela pessoa: já lidas, e o resto do chat não muda.
    let mut media = Vec::new();
    let mut messages = Vec::with_capacity(converted.len());
    for (mut m, r) in converted {
      m.is_read = true;
      if let Some(r) = r {
        media.push((m.id.clone(), r));
      }
      messages.push(m);
    }
    return Some(WaEvent::HistoryChat {
      meta: ChatMeta {
        jid: chat_jid,
        is_group: jid.is_group(),
        ..Default::default()
      },
      last_ts: None,
      messages,
      media,
      on_demand: true,
      hidden_id: None,
    });
  }

  // As `unread` mensagens recebidas mais recentes são as não lidas.
  let mut left = unread as usize;
  for (m, _) in converted.iter_mut().filter(|(m, _)| !m.from_me) {
    if left == 0 {
      m.is_read = true;
    } else {
      m.is_read = false;
      left -= 1;
    }
  }
  let mut media = Vec::new();
  let mut messages = Vec::new();
  // A mais nova fica de âncora; se já foi lida, guardada sem aparecer (a conversa abre
  // vazia na primeira vez, e ela surge no primeiro "carregar mensagens").
  let mut hidden_id = None;
  for (i, (m, r)) in converted.into_iter().enumerate() {
    if m.is_read && i > 0 {
      continue;
    }
    if m.is_read {
      hidden_id = Some(m.id.clone());
    }
    if let Some(r) = r {
      media.push((m.id.clone(), r));
    }
    messages.push(m);
  }

  let last_ts = conv
    .conversation_timestamp
    .or(conv.last_msg_timestamp)
    .and_then(|t| i64::try_from(t).ok())
    .or_else(|| messages.first().map(|m| m.ts));

  Some(WaEvent::HistoryChat {
    meta: ChatMeta {
      jid: chat_jid,
      // Conversa individual: o nome vai para `contacts` (ver `conversation_people`).
      name: if jid.is_group() {
        conv.name.as_deref().and_then(non_empty)
      } else {
        None
      },
      is_group: jid.is_group(),
      unread_count: Some(if unread == 0 && marked_unread {
        1
      } else {
        unread
      }),
      archived: conv.archived,
      pinned: conv.pinned.map(|p| p > 0),
      muted_until: conv.mute_end_time.map(history_mute_ms),
    },
    last_ts,
    messages,
    media,
    on_demand: false,
    hidden_id,
  })
}

/// `muteEndTime` do histórico em ms; aceita segundos (valores pequenos demais para ms).
fn history_mute_ms(t: u64) -> i64 {
  let t = i64::try_from(t).unwrap_or(-1);
  if t > 0 && t < 100_000_000_000 {
    t * 1000
  } else {
    t
  }
}

/// Nomes e ligação `@lid` <-> telefone vindos de uma conversa do histórico.
fn conversation_people(conv: &wa::Conversation) -> Vec<WaEvent> {
  let Some(jid) = normalize(Some(&conv.id)) else {
    return vec![];
  };
  if jid.ends_with("@g.us") {
    return group_push_names(conv);
  }
  let mut out = vec![];
  let name = conv
    .name
    .as_deref()
    .or(conv.display_name.as_deref())
    .and_then(clean_name);
  if name.is_some() {
    out.push(WaEvent::Contact(Contact {
      jid: jid.clone(),
      push_name: name,
      ..Default::default()
    }));
  }
  let lid = if jid.ends_with("@lid") {
    Some(jid.clone())
  } else {
    normalize(conv.lid_jid.as_deref())
  };
  let pn = if jid.ends_with("@s.whatsapp.net") {
    Some(jid)
  } else {
    normalize(conv.pn_jid.as_deref())
  };
  if let (Some(lid), Some(pn)) = (lid, pn) {
    out.push(WaEvent::LidMap { lid, pn });
  }
  out
}

/// Apelido de cada participante, pelo `pushName` das mensagens do grupo.
fn group_push_names(conv: &wa::Conversation) -> Vec<WaEvent> {
  let mut seen = HashSet::new();
  conv
    .messages
    .iter()
    .filter_map(|hm| hm.message.as_option())
    .filter_map(|wmi| {
      let sender = wmi
        .key
        .as_option()
        .and_then(|k| k.participant.as_deref())
        .or(wmi.participant.as_deref());
      Some((
        normalize(sender)?,
        wmi.push_name.as_deref().and_then(clean_name)?,
      ))
    })
    .filter(|(jid, _)| seen.insert(jid.clone()))
    .map(|(jid, name)| {
      WaEvent::Contact(Contact {
        jid,
        push_name: Some(name),
        ..Default::default()
      })
    })
    .collect()
}

fn convert_history_msg(
  wmi: &wa::WebMessageInfo,
  chat_jid: &str,
  is_group: bool,
) -> Option<(Message, Option<MediaRef>)> {
  let key = wmi.key.as_option()?;
  let id = key.id.clone()?;
  let from_me = key.from_me.unwrap_or(false);
  let Classified {
    kind,
    body,
    quoted_id,
    media,
    mentions,
  } = classify(wmi.message.as_option()?)?;
  use wa::web_message_info::Status;
  let status = from_me.then_some(match wmi.status {
    Some(Status::READ | Status::PLAYED) => MsgStatus::Read,
    Some(Status::DELIVERY_ACK) => MsgStatus::Delivered,
    _ => MsgStatus::Sent,
  });
  let sender_jid = if from_me {
    None
  } else if is_group {
    key.participant.clone().or_else(|| wmi.participant.clone())
  } else {
    Some(chat_jid.to_string())
  };
  let msg = Message {
    id,
    chat_jid: chat_jid.to_string(),
    sender_jid,
    sender_name: None,
    from_me,
    ts: wmi
      .message_timestamp
      .and_then(|t| i64::try_from(t).ok())
      .unwrap_or(0),
    kind,
    body,
    quoted_id,
    status,
    is_read: true,
    media: media.as_ref().map(MediaRef::info),
    edited: false,
    starred: false,
    pinned: false,
    mentions,
    reactions: history_reactions(wmi, chat_jid, is_group),
  };
  Some((msg, media))
}

/// Reações que vêm junto da mensagem no histórico (as vazias foram tiradas).
fn history_reactions(wmi: &wa::WebMessageInfo, chat_jid: &str, is_group: bool) -> Vec<Reaction> {
  wmi
    .reactions
    .iter()
    .filter_map(|r| {
      let emoji = r.text.clone().filter(|t| !t.is_empty())?;
      let key = r.key.as_option()?;
      let sender_jid = if key.from_me.unwrap_or(false) {
        None
      } else if is_group {
        Some(key.participant.clone()?)
      } else {
        Some(chat_jid.to_string())
      };
      Some(Reaction {
        emoji,
        sender_jid,
        sender_name: None,
        ts_ms: r.sender_timestamp_ms.unwrap_or(0),
      })
    })
    .collect()
}

struct Classified {
  kind: MessageKind,
  /// Texto ou legenda.
  body: Option<String>,
  quoted_id: Option<String>,
  /// Imagem ou figurinha que dá para baixar depois.
  media: Option<MediaRef>,
  mentions: Vec<Mention>,
}

/// `None` para mensagens que não aparecem na conversa (reações, edições,
/// apagamentos, controle de protocolo).
fn classify(message: &wa::Message) -> Option<Classified> {
  let m = base_message(message);
  if m.protocol_message.is_set() || m.reaction_message.is_set() {
    return None;
  }

  let caption = m.get_caption().map(str::to_string);
  let mut media = None;
  let (kind, body, ctx) = if let Some(text) = m.conversation.as_deref() {
    (MessageKind::Text, Some(text.to_string()), None)
  } else if let Some(ext) = m.extended_text_message.as_option() {
    (
      MessageKind::Text,
      ext.text.clone(),
      ext.context_info.as_option(),
    )
  } else if let Some(x) = m.image_message.as_option() {
    media = media_ref(
      MessageKind::Image,
      x.direct_path.as_deref(),
      x.media_key.as_deref(),
      x.file_sha256.as_deref(),
      x.file_enc_sha256.as_deref(),
      x.file_length,
      x.mimetype.as_deref(),
      (x.width, x.height, None),
    );
    (MessageKind::Image, caption, x.context_info.as_option())
  } else if let Some(x) = m
    .video_message
    .as_option()
    // Vídeo redondo (PTV) usa o mesmo formato de vídeo.
    .or(m.ptv_message.as_option())
  {
    media = media_ref(
      MessageKind::Video,
      x.direct_path.as_deref(),
      x.media_key.as_deref(),
      x.file_sha256.as_deref(),
      x.file_enc_sha256.as_deref(),
      x.file_length,
      x.mimetype.as_deref(),
      (x.width, x.height, x.seconds),
    );
    (MessageKind::Video, caption, x.context_info.as_option())
  } else if let Some(x) = m.audio_message.as_option() {
    media = media_ref(
      MessageKind::Audio,
      x.direct_path.as_deref(),
      x.media_key.as_deref(),
      x.file_sha256.as_deref(),
      x.file_enc_sha256.as_deref(),
      x.file_length,
      x.mimetype.as_deref(),
      (None, None, x.seconds),
    );
    (MessageKind::Audio, None, x.context_info.as_option())
  } else if let Some(x) = m.document_message.as_option() {
    media = media_ref(
      MessageKind::Doc,
      x.direct_path.as_deref(),
      x.media_key.as_deref(),
      x.file_sha256.as_deref(),
      x.file_enc_sha256.as_deref(),
      x.file_length,
      x.mimetype.as_deref(),
      (None, None, None),
    )
    .map(|r| MediaRef {
      file_name: x.file_name.clone(),
      ..r
    });
    let body = caption.or_else(|| x.file_name.clone());
    (MessageKind::Doc, body, x.context_info.as_option())
  } else if let Some(x) = m.sticker_message.as_option() {
    // Figurinhas Lottie (animação vetorial) não são imagem; ficam como texto.
    if x.is_lottie != Some(true) {
      // Figurinha com som: o áudio vem dentro dela.
      let sound = x.audio_message.as_option().and_then(|a| {
        media_ref(
          MessageKind::Audio,
          a.direct_path.as_deref(),
          a.media_key.as_deref(),
          a.file_sha256.as_deref(),
          a.file_enc_sha256.as_deref(),
          a.file_length,
          a.mimetype.as_deref(),
          (None, None, a.seconds),
        )
      });
      media = media_ref(
        MessageKind::Sticker,
        x.direct_path.as_deref(),
        x.media_key.as_deref(),
        x.file_sha256.as_deref(),
        x.file_enc_sha256.as_deref(),
        x.file_length,
        x.mimetype.as_deref(),
        (x.width, x.height, None),
      )
      .map(|r| MediaRef {
        sound: sound.map(Box::new),
        ..r
      });
    }
    (MessageKind::Sticker, None, x.context_info.as_option())
  } else if has_visible_content(m) {
    (MessageKind::Other, None, None)
  } else {
    // Sem o conteúdo (nem o tipo) não há o que mostrar além do aviso; os números dos
    // campos no log dizem o que chegou.
    let fields = unrecognized_fields(m)?;
    tracing::info!(fields = ?fields, "mensagem de tipo não reconhecido");
    (MessageKind::Unknown, None, None)
  };
  let quoted_id = ctx.and_then(|c| c.stanza_id.clone());
  let mut mentions: Vec<Mention> = ctx
    .map(|c| c.mentioned_jid.iter().map(Mention::new).collect())
    .unwrap_or_default();
  // "@todos": não traz jid nenhum; o WhatsApp sinaliza em `nonJidMentions`.
  if let Some(n) = ctx.and_then(|c| c.non_jid_mentions).filter(|n| *n != 0) {
    tracing::info!(non_jid_mentions = n, "mensagem marca todos do grupo");
    mentions.push(Mention::new(crate::model::MENTION_EVERYONE));
  }
  Some(Classified {
    kind,
    body,
    quoted_id,
    media,
    mentions,
  })
}

/// Referência de download; `None` se faltar o que o CDN exige.
#[allow(clippy::too_many_arguments)]
fn media_ref(
  kind: MessageKind,
  direct_path: Option<&str>,
  media_key: Option<&[u8]>,
  file_sha256: Option<&[u8]>,
  file_enc_sha256: Option<&[u8]>,
  file_length: Option<u64>,
  mimetype: Option<&str>,
  (width, height, seconds): (Option<u32>, Option<u32>, Option<u32>),
) -> Option<MediaRef> {
  Some(MediaRef {
    kind,
    direct_path: direct_path.filter(|p| !p.is_empty())?.to_string(),
    media_key: media_key.map(<[u8]>::to_vec),
    file_sha256: file_sha256?.to_vec(),
    file_enc_sha256: file_enc_sha256.map(<[u8]>::to_vec),
    file_length: file_length?,
    mimetype: mimetype.map(str::to_string),
    width,
    height,
    seconds,
    file_name: None,
    sound: None,
  })
}

/// A mensagem de dentro dos invólucros: os que a lib já tira (encaminhada por outro aparelho,
/// temporária, visualização única, edição...) e os `FutureProofMessage` que embrulham
/// conteúdo comum (figurinha com som, foto de álbum, menção a grupo...).
fn base_message(message: &wa::Message) -> &wa::Message {
  let mut m = message.get_base_message();
  loop {
    let inner = [
      &m.audio_sticker_message,
      &m.lottie_sticker_message,
      &m.associated_child_message,
      &m.group_mentioned_message,
      &m.limit_sharing_message,
      &m.bot_forwarded_message,
    ]
    .into_iter()
    .find_map(|w| w.as_option().and_then(|w| w.message.as_option()));
    match inner {
      Some(next) => m = next.get_base_message(),
      None => return m,
    }
  }
}

/// Campos da `Message` que só acompanham o conteúdo: a chave do grupo (normal e
/// "fast ratchet") e o `messageContextInfo`, que toda mensagem atual traz.
const COMPANION_FIELDS: [u32; 3] = [2, 15, 35];
const CONTEXT_INFO_FIELD: u32 = 35;

/// Campos que não são conteúdo para mostrar: chamada, protocolo (apagar, editar...),
/// reação, sincronização de figurinhas, voto e opção de enquete, manter e fixar na
/// conversa, histórico, comentário e resposta a evento cifrados, álbum (as fotos chegam
/// cada uma na sua mensagem), tarefa de bot, interação com figurinha de status e chaves.
const CONTROL_FIELDS: [u32; 20] = [
  10, 12, 31, 46, 47, 50, 51, 56, 63, 70, 71, 76, 82, 83, 100, 102, 110, 121, 123, 127,
];

/// Números dos campos de uma mensagem sem nada que o app saiba mostrar, ou `None` se ela
/// é só de controle. Mensagem vazia com `messageContextInfo` também conta: é como chega um
/// tipo novo, que a lib não conhece e descarta ao decodificar.
fn unrecognized_fields(m: &wa::Message) -> Option<Vec<u32>> {
  use buffa::Message as _;
  let fields = top_level_fields(&m.encode_to_vec());
  let content: Vec<u32> = fields
    .iter()
    .copied()
    .filter(|f| !COMPANION_FIELDS.contains(f))
    .collect();
  if content.iter().any(|f| CONTROL_FIELDS.contains(f)) {
    return None;
  }
  if content.is_empty() && !fields.contains(&CONTEXT_INFO_FIELD) {
    return None;
  }
  Some(content)
}

/// Números dos campos de primeiro nível de uma mensagem protobuf, sem repetir.
fn top_level_fields(mut buf: &[u8]) -> Vec<u32> {
  fn varint(buf: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
      let (&byte, rest) = buf.split_first()?;
      *buf = rest;
      value |= u64::from(byte & 0x7f) << shift;
      if byte & 0x80 == 0 {
        return Some(value);
      }
    }
    None
  }
  let mut fields = Vec::new();
  while let Some(key) = varint(&mut buf) {
    let skip = match key & 7 {
      0 => varint(&mut buf).map(|_| 0),
      1 => Some(8),
      2 => varint(&mut buf).and_then(|len| usize::try_from(len).ok()),
      5 => Some(4),
      _ => None,
    };
    let Some(skip) = skip.filter(|n| *n <= buf.len()) else {
      break;
    };
    buf = &buf[skip..];
    let number = u32::try_from(key >> 3).unwrap_or(0);
    if !fields.contains(&number) {
      fields.push(number);
    }
  }
  fields
}

/// Outros tipos que aparecem na conversa (localização, contato, enquete...).
fn has_visible_content(m: &wa::Message) -> bool {
  m.location_message.is_set()
    || m.live_location_message.is_set()
    || m.contact_message.is_set()
    || m.contacts_array_message.is_set()
    || m.poll_creation_message.is_set()
    || m.poll_creation_message_v3.is_set()
    || m.event_message.is_set()
}

/// Até quando apagar: a última mensagem citada pelo celular; sem ela, o momento da ação
/// (nunca o que chegou depois).
fn range_upto(
  range: Option<&wa::sync_action_value::SyncActionMessageRange>,
  action_secs: i64,
) -> i64 {
  range
    .and_then(|r| r.last_message_timestamp)
    .filter(|t| *t > 0)
    .unwrap_or(action_secs)
}

/// Que tipo de jid é (para log, sem identificar ninguém).
fn jid_kind(jid: &str) -> &'static str {
  match jid.rsplit_once('@').map(|(_, s)| s) {
    Some("lid") => "lid",
    Some("s.whatsapp.net") => "telefone",
    Some("g.us") => "grupo",
    _ => "outro",
  }
}

fn parse_jid(s: &str) -> Result<Jid> {
  s.parse().map_err(|e| anyhow!("jid inválido: {e}"))
}

fn non_empty(s: &str) -> Option<String> {
  let t = s.trim();
  (!t.is_empty()).then(|| t.to_string())
}

/// Nome de pessoa utilizável; descarta vazios e números mascarados ("+55∙∙∙65").
fn clean_name(s: &str) -> Option<String> {
  non_empty(s).filter(|n| !n.contains('\u{2219}'))
}

/// Jid sem dispositivo (`5511...@s.whatsapp.net`, `123...@lid`), se válido.
fn normalize(jid: Option<&str>) -> Option<String> {
  jid?.parse::<Jid>().ok().map(|j| j.to_non_ad_string())
}

fn pn_jid(phone: &str) -> String {
  format!("{phone}@s.whatsapp.net")
}

fn now_secs() -> i64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_secs() as i64)
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn context() -> buffa::MessageField<wa::MessageContextInfo> {
    buffa::MessageField::some(wa::MessageContextInfo::default())
  }

  fn kind(m: &wa::Message) -> Option<MessageKind> {
    classify(m).map(|c| c.kind)
  }

  fn group_update(author: Option<&str>, action: GroupNotificationAction) -> GroupUpdate {
    GroupUpdate::builder()
      .group_jid("1-2@g.us".parse().unwrap())
      .maybe_participant(author.map(|a| a.parse().unwrap()))
      .timestamp(Default::default())
      .is_lid_addressing_mode(true)
      .action(action)
      .build()
  }

  fn person(lid: &str) -> Vec<GroupParticipantInfo> {
    vec![GroupParticipantInfo {
      jid: lid.parse().unwrap(),
      phone_number: None,
      display_name: None,
      r#type: None,
      lid: None,
      username: None,
      join_time: None,
      group_history_sent_state: None,
    }]
  }

  #[test]
  fn group_notice_tells_who_acted_from_who_was_affected() {
    use GroupNotificationAction as A;
    let add = |reason: Option<&str>| A::Add {
      participants: person("7@lid"),
      reason: reason.map(Into::into),
    };
    let remove = || A::Remove {
      participants: person("7@lid"),
      reason: None,
    };
    let cases = [
      (Some("1@lid"), add(None), ChatNotice::Added),
      (Some("1@lid"), add(Some("invite")), ChatNotice::Joined),
      (Some("7@lid"), add(None), ChatNotice::Joined),
      (None, add(None), ChatNotice::Joined),
      (Some("1@lid"), remove(), ChatNotice::Removed),
      (Some("7@lid"), remove(), ChatNotice::Left),
    ];
    for (author, action, want) in cases {
      let u = group_update(author, action);
      let (notice, people) = group_notice(&u).unwrap();
      assert_eq!(notice, want, "{author:?}");
      assert_eq!(people.len(), 1);
    }
  }

  #[test]
  fn group_notice_skips_what_nobody_needs_to_see() {
    let u = group_update(None, GroupNotificationAction::Reports);
    assert!(group_notice(&u).is_none());
  }

  #[test]
  fn reads_top_level_field_numbers() {
    use buffa::Message as _;
    let m = wa::Message {
      conversation: Some("oi".into()),
      message_context_info: context(),
      ..Default::default()
    };
    assert_eq!(top_level_fields(&m.encode_to_vec()), vec![1, 35]);
    assert!(top_level_fields(&[0xff]).is_empty(), "lixo não trava");
  }

  #[test]
  fn empty_message_with_context_is_unknown() {
    // Tipo novo que a lib descartou ao decodificar: sobra só o messageContextInfo.
    let m = wa::Message {
      message_context_info: context(),
      ..Default::default()
    };
    assert_eq!(kind(&m), Some(MessageKind::Unknown));
    assert_eq!(kind(&wa::Message::default()), None, "vazia de verdade some");
  }

  #[test]
  fn known_but_unsupported_type_is_unknown() {
    let m = wa::Message {
      group_invite_message: buffa::MessageField::some(Default::default()),
      message_context_info: context(),
      ..Default::default()
    };
    assert_eq!(kind(&m), Some(MessageKind::Unknown));
  }

  #[test]
  fn control_messages_stay_hidden() {
    let pin = wa::Message {
      pin_in_chat_message: buffa::MessageField::some(Default::default()),
      message_context_info: context(),
      ..Default::default()
    };
    let key_only = wa::Message {
      sender_key_distribution_message: buffa::MessageField::some(Default::default()),
      ..Default::default()
    };
    assert_eq!(kind(&pin), None);
    assert_eq!(kind(&key_only), None);
  }

  #[test]
  fn sticker_with_sound_keeps_image_and_sound() {
    let audio = wa::message::AudioMessage {
      direct_path: Some("/v/som".into()),
      file_sha256: Some(vec![1; 32]),
      file_length: Some(9),
      mimetype: Some("audio/ogg; codecs=opus".into()),
      seconds: Some(3),
      ..Default::default()
    };
    let sticker = wa::message::StickerMessage {
      direct_path: Some("/v/fig".into()),
      file_sha256: Some(vec![2; 32]),
      file_length: Some(99),
      mimetype: Some("image/webp".into()),
      audio_message: buffa::MessageField::some(audio),
      ..Default::default()
    };
    let m = wa::Message {
      audio_sticker_message: buffa::MessageField::some(wa::message::FutureProofMessage {
        message: buffa::MessageField::some(wa::Message {
          sticker_message: buffa::MessageField::some(sticker),
          ..Default::default()
        }),
      }),
      message_context_info: context(),
      ..Default::default()
    };
    let c = classify(&m).unwrap();
    assert_eq!(c.kind, MessageKind::Sticker);
    let media = c.media.unwrap();
    assert_eq!(media.direct_path, "/v/fig");
    let sound = media.sound.unwrap();
    assert_eq!(
      (sound.kind, sound.direct_path.as_str()),
      (MessageKind::Audio, "/v/som")
    );
    assert_eq!(sound.seconds, Some(3));
  }

  #[test]
  fn wrapped_content_is_unwrapped() {
    let inner = wa::Message {
      image_message: buffa::MessageField::some(Default::default()),
      ..Default::default()
    };
    let m = wa::Message {
      associated_child_message: buffa::MessageField::some(wa::message::FutureProofMessage {
        message: buffa::MessageField::some(inner),
      }),
      ..Default::default()
    };
    assert_eq!(kind(&m), Some(MessageKind::Image));
  }
}
