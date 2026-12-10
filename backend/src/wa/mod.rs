//! Integração com o WhatsApp, isolada atrás de [`WhatsApp`] e [`WaEvent`].
//!
//! Só `whatsapp_rust_impl` importa tipos da biblioteca; o resto do backend
//! conversa com este módulo pelos tipos de [`crate::model`].

mod qr;
mod whatsapp_rust_impl;

use anyhow::Result;
use async_trait::async_trait;

use crate::model::{
  ChatAction, ChatMeta, ConnState, Contact, MediaRef, Message, MessageAction, MsgStatus, Quote,
  Typing,
};

pub use qr::svg as qr_svg;
pub use whatsapp_rust_impl::{start, WaOptions};

/// Eventos já normalizados que o backend grava no banco e repassa ao front.
#[derive(Debug, Clone)]
pub enum WaEvent {
  Connection(ConnState),
  /// Os nossos jids (telefone e `@lid`), a cada conexão.
  Me {
    jids: Vec<String>,
  },
  /// Mensagem apagada para todos por quem mandou.
  Revoked {
    chat_jid: String,
    id: String,
  },
  /// Mensagem editada por quem mandou: o texto (ou a legenda) novo.
  Edited {
    chat_jid: String,
    id: String,
    body: String,
  },
  /// Mensagem apagada para nós em outro aparelho.
  DeletedForMe {
    chat_jid: String,
    id: String,
  },
  /// Estrela posta/tirada em outro aparelho.
  Starred {
    chat_jid: String,
    id: String,
    starred: bool,
  },
  /// Reação posta (ou trocada) numa mensagem; `emoji` vazio tira a reação.
  Reaction {
    chat_jid: String,
    msg_id: String,
    /// Quem reagiu; `None` = nós (de outro aparelho).
    sender_jid: Option<String>,
    emoji: String,
    ts_ms: i64,
  },
  /// Alguém começou (`Some`) ou parou (`None`) de digitar ou gravar áudio. Não é gravado.
  Typing {
    chat_jid: String,
    /// Quem (em grupos é diferente da conversa).
    sender_jid: String,
    typing: Option<Typing>,
  },
  /// Uma pessoa ficou online ou offline (só das conversas que estamos acompanhando).
  Presence {
    jid: String,
    online: bool,
    /// Visto por último (segundos), quando ela deixa mostrar.
    last_seen: Option<i64>,
  },
  /// Mensagem fixada (até `until_ms`) ou desafixada (`None`).
  Pinned {
    chat_jid: String,
    id: String,
    until_ms: Option<i64>,
  },
  /// Mensagem nova (ao vivo ou entregue na reconexão), com a referência da mídia.
  Message {
    msg: Message,
    media: Option<Box<MediaRef>>,
  },
  /// Aviso da conversa (foto, nome, quem entrou ou saiu…). Só entra em conversa que existe,
  /// e não conta como mensagem: nem não lida, nem notificação, nem prévia na lista.
  Notice {
    msg: Message,
    /// Nome novo do grupo, quando foi o que mudou.
    group_name: Option<String>,
  },
  /// Chat vindo da sincronização inicial, com as mensagens recentes dele.
  HistoryChat {
    meta: ChatMeta,
    last_ts: Option<i64>,
    messages: Vec<Message>,
    /// Referências de mídia por id de mensagem.
    media: Vec<(String, MediaRef)>,
    /// Resposta a um pedido de mensagens antigas (não muda contador nem chat).
    on_demand: bool,
    /// Guardada sem aparecer até o primeiro "carregar mensagens" (a âncora).
    hidden_id: Option<String>,
  },
  /// Recibo de mensagem enviada por nós.
  Status {
    chat_jid: String,
    ids: Vec<String>,
    status: MsgStatus,
  },
  /// Mensagens recebidas foram lidas em outro aparelho nosso (celular).
  /// A conversa sai pelo id das mensagens: o recibo nem sempre diz qual é, e às vezes
  /// a identifica por `@lid` quando ela está guardada pelo telefone (ou o contrário).
  ReadElsewhere {
    ids: Vec<String>,
  },
  /// Chat marcado como lido/não lido em outro aparelho.
  ChatRead {
    chat_jid: String,
    read: bool,
  },
  /// Nome de grupo, fixação ou silêncio alterados.
  ChatMeta(ChatMeta),
  /// Conversa arquivada/desarquivada no celular.
  PhoneArchive {
    chat_jid: String,
    archived: bool,
  },
  /// Conversa apagada (`clear = false`) ou limpa (`clear = true`) no celular: some o que
  /// chegou até `upto` (segundos); o que veio depois fica.
  ChatCleared {
    chat_jid: String,
    upto: i64,
    clear: bool,
    keep_starred: bool,
  },
  /// Nome da agenda ou apelido de uma pessoa.
  Contact(Contact),
  /// O `@lid` corresponde a este jid de telefone (`@s.whatsapp.net`).
  LidMap {
    lid: String,
    pn: String,
  },
}

/// Arquivo para enviar (imagem, vídeo, mensagem de voz ou documento).
#[derive(Debug, Clone)]
pub struct OutgoingMedia {
  /// `Image`, `Video`, `Audio` (mensagem de voz) ou `Doc`.
  pub kind: crate::model::MessageKind,
  pub bytes: Vec<u8>,
  pub mimetype: String,
  pub file_name: Option<String>,
  pub caption: Option<String>,
  pub width: Option<u32>,
  pub height: Option<u32>,
  pub seconds: Option<u32>,
  /// Mensagem de voz (`Audio`): toca como gravada na hora, com a forma de onda.
  pub voice: bool,
  /// 64 valores de 0 a 100 (a forma de onda que o celular desenha na mensagem de voz).
  pub waveform: Option<Vec<u8>>,
}

/// Referência a uma mensagem recebida, para recibo de leitura.
#[derive(Debug, Clone)]
pub struct UnreadRef {
  pub id: String,
  /// Remetente; necessário em grupos.
  pub sender_jid: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Sent {
  pub id: String,
  pub ts: i64,
}

#[async_trait]
pub trait WhatsApp: Send + Sync {
  fn state(&self) -> ConnState;

  /// Conteúdo do QR de pareamento atual, enquanto não há celular pareado.
  fn pairing_qr(&self) -> Option<String>;

  /// Envia uma mensagem de texto, opcionalmente respondendo (citando) outra.
  async fn send_text(&self, chat_jid: &str, text: &str, quote: Option<&Quote>) -> Result<Sent>;

  /// Troca o texto de uma mensagem de texto nossa (para todos).
  async fn edit_text(&self, msg: &Message, text: &str) -> Result<()>;

  /// Favorita, fixa, apaga ou denuncia uma mensagem (também no celular).
  async fn message_action(&self, msg: &Message, action: MessageAction) -> Result<()>;

  /// Reage a uma mensagem; `emoji` vazio tira a nossa reação.
  async fn react(&self, msg: &Message, emoji: &str) -> Result<()>;

  /// Encaminha uma mensagem (texto ou mídia, sem subir o arquivo de novo).
  async fn forward(&self, to_jid: &str, msg: &Message, media: Option<&MediaRef>) -> Result<Sent>;

  /// Pede ao celular até `count` mensagens anteriores a `anchor`; elas chegam depois,
  /// como [`WaEvent::HistoryChat`] com `on_demand`.
  async fn request_history(&self, anchor: &Message, count: u32) -> Result<()>;

  /// Arquiva, fixa, silencia ou marca como não lida, também no celular.
  async fn chat_action(&self, chat_jid: &str, action: ChatAction) -> Result<()>;

  /// Envia recibos de leitura e marca o chat como lido nos outros aparelhos.
  async fn mark_read(&self, chat_jid: &str, unread: &[UnreadRef]) -> Result<()>;

  /// Sobe o arquivo (criptografado) para o CDN e envia a mensagem. Devolve também a
  /// referência para baixar de novo depois.
  async fn send_media(&self, chat_jid: &str, media: OutgoingMedia) -> Result<(Sent, MediaRef)>;

  /// Baixa e descriptografa uma imagem ou figurinha do CDN (só em memória).
  async fn download_media(&self, media: &MediaRef) -> Result<Vec<u8>>;

  /// Foto de perfil de uma pessoa ou grupo: a miniatura ou (`full`) a grande. `None` se não
  /// houver.
  async fn profile_picture(&self, jid: &str, full: bool) -> Result<Option<Vec<u8>>>;

  /// Pede ao WhatsApp a agenda inteira de novo; cada contato salvo chega como
  /// [`WaEvent::Contact`] com `contact_name`.
  async fn resync_contacts(&self) -> Result<()>;

  /// Canais assinados: (jid, nome).
  async fn channels(&self) -> Result<Vec<(String, String)>>;

  /// Grupos de que a pessoa participa: (jid, assunto). Comunidades (o grupo-pai, que não
  /// recebe mensagens) ficam de fora.
  async fn groups(&self) -> Result<Vec<(String, String)>>;

  /// Assunto do grupo; `None` para outros jids.
  async fn chat_title(&self, jid: &str) -> Result<Option<String>>;

  /// Jid de telefone de um `@lid`, pelo que a sessão já aprendeu (sem rede).
  async fn phone_for_lid(&self, lid_jid: &str) -> Result<Option<String>>;

  /// Procura um telefone (só dígitos, com DDI) no WhatsApp. `None`: não tem conta. Senão,
  /// o jid de telefone que o WhatsApp usa (pode diferir do digitado, como o 9 a mais) e o
  /// `@lid`, quando o servidor informa.
  async fn lookup_phone(&self, digits: &str) -> Result<Option<(String, Option<String>)>>;

  /// Passa a receber "online" e "digitando…" destas conversas individuais (deixa de
  /// acompanhar as outras). Só o que os outros fazem: o nosso "digitando" nunca é enviado.
  async fn watch_presence(&self, chat_jids: &[String]) -> Result<()>;

  /// Alguém está (ou deixou de estar) lendo uma conversa no app. Só nesse caso o
  /// aparelho aparece online, para não silenciar as notificações do celular. O aviso
  /// expira sozinho e precisa ser renovado.
  fn set_reading(&self, reading: bool);

  /// Fecha a conexão e grava o estado pendente da sessão.
  async fn shutdown(&self);
}
