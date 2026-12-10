//! Tipos de domínio compartilhados entre `wa`, `store` e `api`.
//!
//! Nada aqui depende da biblioteca do WhatsApp: é o contrato que permite
//! trocar a implementação de `wa` sem mexer no resto.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
  Text,
  Image,
  Audio,
  Video,
  Doc,
  Sticker,
  /// Visualização única: o WhatsApp não entrega o conteúdo a aparelhos conectados.
  ViewOnce,
  /// Apagada para todos por quem mandou.
  Revoked,
  Other,
  /// Tipo que o app ainda não reconhece (novo no WhatsApp, por exemplo): aparece com
  /// aviso, para não sumir da conversa sem ninguém saber.
  Unknown,
  /// Aviso da conversa ("Fulano mudou a foto do grupo"): o corpo é um [`ChatNotice`] em JSON,
  /// `sender_jid` é quem fez e `mentions`, quem sofreu a ação.
  Notice,
}

impl MessageKind {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Text => "text",
      Self::Image => "image",
      Self::Audio => "audio",
      Self::Video => "video",
      Self::Doc => "doc",
      Self::Sticker => "sticker",
      Self::ViewOnce => "view_once",
      Self::Revoked => "revoked",
      Self::Other => "other",
      Self::Unknown => "unknown",
      Self::Notice => "notice",
    }
  }

  pub fn parse(s: &str) -> Self {
    match s {
      "text" => Self::Text,
      "image" => Self::Image,
      "audio" => Self::Audio,
      "video" => Self::Video,
      "doc" => Self::Doc,
      "sticker" => Self::Sticker,
      "view_once" => Self::ViewOnce,
      "revoked" => Self::Revoked,
      "unknown" => Self::Unknown,
      "notice" => Self::Notice,
      _ => Self::Other,
    }
  }
}

/// O que aconteceu na conversa. O texto é montado no front, com os nomes atuais das pessoas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatNotice {
  Picture,
  PictureRemoved,
  Subject {
    name: String,
  },
  Description,
  DescriptionRemoved,
  Created,
  /// Adicionadas por alguém.
  Added,
  /// Entrou por conta própria (link de convite, comunidade).
  Joined,
  Removed,
  Left,
  Promoted,
  Demoted,
  /// Só administradores editam os dados do grupo.
  Locked {
    on: bool,
  },
  /// Só administradores mandam mensagens.
  AdminsOnly {
    on: bool,
  },
  /// Entrada de pessoas depende da aprovação de um administrador.
  Approval {
    on: bool,
  },
  /// Quem pode adicionar pessoas: todos (`true`) ou só administradores.
  MembersAdd {
    on: bool,
  },
  InviteReset,
  /// Mensagens temporárias; 0 = desligadas.
  Ephemeral {
    seconds: u32,
  },
  MessagePinned,
}

/// Estado de entrega de uma mensagem enviada por nós.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MsgStatus {
  Sent,
  Delivered,
  Read,
}

impl MsgStatus {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Sent => "sent",
      Self::Delivered => "delivered",
      Self::Read => "read",
    }
  }

  pub fn parse(s: &str) -> Option<Self> {
    match s {
      "sent" => Some(Self::Sent),
      "delivered" => Some(Self::Delivered),
      "read" => Some(Self::Read),
      _ => None,
    }
  }
}

/// O que a pessoa está fazendo na conversa agora.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Typing {
  /// Digitando.
  Text,
  /// Gravando áudio.
  Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
  Connecting,
  WaitingQr,
  Connected,
  Disconnected,
  LoggedOut,
}

/// Mensagem normalizada, vinda ao vivo ou do pacote de histórico recente.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
  pub id: String,
  pub chat_jid: String,
  pub sender_jid: Option<String>,
  /// Nome do remetente para exibição (agenda, apelido ou telefone); não é gravado.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub sender_name: Option<String>,
  pub from_me: bool,
  /// Unix seconds.
  pub ts: i64,
  pub kind: MessageKind,
  pub body: Option<String>,
  pub quoted_id: Option<String>,
  pub status: Option<MsgStatus>,
  pub is_read: bool,
  /// Imagem ou figurinha que pode ser baixada (`GET .../media`).
  #[serde(skip_serializing_if = "Option::is_none")]
  pub media: Option<MediaInfo>,
  /// Editada por quem mandou (o texto já é o novo).
  #[serde(default)]
  pub edited: bool,
  /// Favoritada (estrela).
  #[serde(default)]
  pub starred: bool,
  /// Fixada na conversa (para todos), e ainda dentro do prazo.
  #[serde(default)]
  pub pinned: bool,
  /// Pessoas marcadas (`@`) no texto ou na legenda.
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub mentions: Vec<Mention>,
  /// Reações (uma por pessoa), da mais antiga para a mais nova.
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub reactions: Vec<Reaction>,
}

impl Message {
  /// Aviso da conversa: já nasce lido. `from_me` é decidido ao gravar (o autor pode ser nós).
  pub fn notice(
    id: String,
    chat_jid: String,
    author: Option<String>,
    ts: i64,
    notice: &ChatNotice,
    people: Vec<String>,
  ) -> Self {
    Self {
      id,
      chat_jid,
      sender_jid: author,
      sender_name: None,
      from_me: false,
      ts,
      kind: MessageKind::Notice,
      body: serde_json::to_string(notice).ok(),
      quoted_id: None,
      status: None,
      is_read: true,
      media: None,
      edited: false,
      starred: false,
      pinned: false,
      mentions: people.into_iter().map(Mention::new).collect(),
      reactions: vec![],
    }
  }
}

/// Reação de uma pessoa a uma mensagem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reaction {
  pub emoji: String,
  /// Quem reagiu; `None` = você.
  pub sender_jid: Option<String>,
  /// Nome de exibição de quem reagiu ("Você", agenda, apelido ou `+telefone`); não é gravado.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub sender_name: Option<String>,
  /// Unix ms.
  #[serde(skip)]
  pub ts_ms: i64,
}

/// Pessoa marcada numa mensagem. No texto ela aparece como `@` + a parte do jid antes do `@`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mention {
  pub jid: String,
  /// Nome de exibição (agenda, apelido, `+telefone` ou "Você"); não é gravado.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub name: Option<String>,
  /// A pessoa marcada é você.
  #[serde(skip_serializing_if = "std::ops::Not::not")]
  pub me: bool,
}

/// "Jid" da marcação de todos do grupo (`@todos`/`@all`). Não é uma pessoa: vem do
/// `ContextInfo.nonJidMentions` e conta como marcação para nós.
pub const MENTION_EVERYONE: &str = "everyone";

impl Mention {
  pub fn new(jid: impl Into<String>) -> Self {
    Self {
      jid: jid.into(),
      name: None,
      me: false,
    }
  }
}

/// O que o front mostra antes de baixar a mídia (só baixa quando pedem).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaInfo {
  /// Tamanho do arquivo em bytes.
  pub size: u64,
  pub mimetype: Option<String>,
  pub width: Option<u32>,
  pub height: Option<u32>,
  /// Duração (vídeo e áudio).
  pub seconds: Option<u32>,
  /// Nome do arquivo (documento).
  pub file_name: Option<String>,
  /// Figurinha com som: o áudio sai em `.../messages/{id}/sound`.
  pub sound: bool,
}

/// Referência para baixar uma mídia do CDN do WhatsApp na hora em que for vista.
///
/// Só isto vai para o banco (caminho, chave e hashes); o arquivo nunca é guardado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRef {
  /// `Image`, `Sticker`, `Video`, `Audio` ou `Doc`.
  pub kind: MessageKind,
  pub direct_path: String,
  pub media_key: Option<Vec<u8>>,
  pub file_sha256: Vec<u8>,
  pub file_enc_sha256: Option<Vec<u8>>,
  pub file_length: u64,
  pub mimetype: Option<String>,
  pub width: Option<u32>,
  pub height: Option<u32>,
  pub seconds: Option<u32>,
  pub file_name: Option<String>,
  /// Som da figurinha com som. No banco vira uma linha à parte (ver `store::sound_key`).
  pub sound: Option<Box<MediaRef>>,
}

impl MediaRef {
  pub fn info(&self) -> MediaInfo {
    MediaInfo {
      size: self.file_length,
      mimetype: self.mimetype.clone(),
      width: self.width,
      height: self.height,
      seconds: self.seconds,
      file_name: self.file_name.clone(),
      sound: self.sound.is_some(),
    }
  }
}

/// Nomes de uma pessoa (chave: jid `@s.whatsapp.net` ou `@lid`). `None` não sobrescreve.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contact {
  pub jid: String,
  /// Nome salvo na agenda do celular.
  pub contact_name: Option<String>,
  /// Nome que a própria pessoa definiu no WhatsApp.
  pub push_name: Option<String>,
}

/// Metadados de chat. Campos `None` não sobrescrevem o que já está no banco.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatMeta {
  pub jid: String,
  pub name: Option<String>,
  pub is_group: bool,
  pub unread_count: Option<u32>,
  pub archived: Option<bool>,
  pub pinned: Option<bool>,
  /// Silenciada até (ms); `Some(-1)` = para sempre, `Some(0)` = não silenciada.
  pub muted_until: Option<i64>,
}

/// Mensagem citada numa resposta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
  pub id: String,
  pub from_me: bool,
  /// Quem mandou (obrigatório em grupo).
  pub sender_jid: Option<String>,
  /// Texto (ou "[imagem]" etc.) que aparece na citação para quem recebe.
  pub text: String,
}

/// Ação numa mensagem pedida pela interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageAction {
  Star(bool),
  /// Fixar para todos por tantos dias (1, 7 ou 30).
  Pin(u32),
  Unpin,
  DeleteForMe,
  /// Apagar para todos (só as nossas).
  DeleteForAll,
  /// Denunciar ao WhatsApp (só as recebidas).
  Report,
}

/// Ação na conversa pedida pela interface (sincroniza com o celular).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatAction {
  Archive(bool),
  Pin(bool),
  /// `None` = para sempre; `Some(ms)` = até esse instante.
  Mute(Option<i64>),
  Unmute,
  MarkUnread,
}
