//! Banco da aplicação (SQLite): chats, mensagens e não lidas.
//!
//! Separado do `whatsapp.db` da biblioteca. As funções síncronas ficam em
//! [`Db`]; [`Store`] as roda em `spawn_blocking` para uso no runtime async.

mod migrations;

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

use crate::model::{
  ChatAction, ChatMeta, Contact, MediaInfo, MediaRef, Mention, Message, MessageKind, MsgStatus,
  Reaction,
};

/// Item da lista de chats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatSummary {
  pub jid: String,
  /// Grupo: assunto. Conversa individual: nome da agenda, senão o apelido.
  pub name: Option<String>,
  /// Telefone (só dígitos) da conversa individual, quando conhecido.
  pub phone: Option<String>,
  pub is_group: bool,
  pub unread_count: u32,
  pub last_msg_ts: Option<i64>,
  pub last_msg_preview: Option<String>,
  /// Status (tiques) da última mensagem, quando ela é nossa.
  pub last_status: Option<MsgStatus>,
  /// Grupos: quem mandou a última mensagem ("Você", agenda, apelido ou `+telefone`).
  pub last_sender: Option<String>,
  pub archived: bool,
  pub pinned: bool,
  /// Silenciada agora (notificações desligadas no celular).
  pub muted: bool,
  /// Excluída no app e sem mensagem nova desde então: fica fora da lista.
  pub deleted: bool,
  /// Jid de quem mandou a última mensagem do grupo (`""` = nós); vira `last_sender`.
  #[serde(skip)]
  last_sender_jid: Option<String>,
}

/// Mensagem recebida ainda não lida, para recibo de leitura.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadMsg {
  pub id: String,
  pub sender_jid: Option<String>,
}

pub struct Db {
  conn: Connection,
}

impl Db {
  pub fn open(path: &Path) -> Result<Self> {
    Self::init(Connection::open(path)?)
  }

  #[cfg(test)]
  pub fn open_in_memory() -> Result<Self> {
    Self::init(Connection::open_in_memory()?)
  }

  fn init(conn: Connection) -> Result<Self> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // `fold(texto)`: minúsculas e sem acento, para a busca achar "acao" em "Ação".
    conn.create_scalar_function(
      "fold",
      1,
      rusqlite::functions::FunctionFlags::SQLITE_UTF8
        | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
      |ctx| Ok(ctx.get::<Option<String>>(0)?.map(|t| fold(&t))),
    )?;
    let mut db = Db { conn };
    migrations::run(&mut db.conn)?;
    Ok(db)
  }

  /// Cria o chat se não existir; campos `None` não sobrescrevem valores salvos.
  pub fn upsert_chat(&self, meta: &ChatMeta) -> Result<()> {
    upsert_chat(&self.conn, meta)
  }

  /// Prévia para a lista, com as marcações já trocadas pelo nome.
  fn named_preview(&self, msg: &Message) -> Result<String> {
    let mut msg = msg.clone();
    self.name_mentions(std::slice::from_mut(&mut msg))?;
    Ok(with_mention_names(&preview(&msg), &msg.mentions))
  }

  /// Preenche o nome de cada pessoa marcada ("Você" para nós).
  pub fn name_mentions(&self, msgs: &mut [Message]) -> Result<()> {
    for m in msgs.iter_mut().flat_map(|m| m.mentions.iter_mut()) {
      if m.jid == crate::model::MENTION_EVERYONE {
        // Marcar todos marca você também.
        m.me = true;
        m.name = Some("todos".into());
        continue;
      }
      m.me = self.is_me(&m.jid)?;
      m.name = if m.me {
        Some("Você".into())
      } else {
        self.person_name(&m.jid)?
      };
    }
    Ok(())
  }

  /// Preenche as reações de cada mensagem, com o nome de quem reagiu.
  pub fn attach_reactions(&self, msgs: &mut [Message]) -> Result<()> {
    let mut stmt = self.conn.prepare_cached(
      "SELECT sender_jid, emoji, ts_ms FROM reactions
       WHERE chat_jid = ?1 AND msg_id = ?2 ORDER BY ts_ms, rowid",
    )?;
    for m in msgs.iter_mut() {
      let rows = stmt.query_map(params![m.chat_jid, m.id], |r| {
        Ok((
          r.get::<_, String>(0)?,
          r.get::<_, String>(1)?,
          r.get::<_, i64>(2)?,
        ))
      })?;
      let mut out = Vec::new();
      for row in rows {
        let (sender, emoji, ts_ms) = row?;
        let (sender_jid, sender_name) = if sender.is_empty() {
          (None, Some("Você".to_string()))
        } else {
          let name = self.person_name(&sender)?;
          (Some(sender), name)
        };
        out.push(Reaction {
          emoji,
          sender_jid,
          sender_name,
          ts_ms,
        });
      }
      m.reactions = out;
    }
    Ok(())
  }

  /// Põe, troca ou (com `emoji` vazio) tira a reação de uma pessoa (`None` = nós).
  /// Reação mais velha que a guardada não vale. Devolve `true` se a mensagem existe.
  pub fn set_reaction(
    &self,
    chat_jid: &str,
    msg_id: &str,
    sender_jid: Option<&str>,
    emoji: &str,
    ts_ms: i64,
  ) -> Result<bool> {
    let exists = self
      .conn
      .query_row(
        "SELECT 1 FROM messages WHERE chat_jid = ?1 AND id = ?2",
        params![chat_jid, msg_id],
        |_| Ok(()),
      )
      .optional()?
      .is_some();
    if !exists {
      return Ok(false);
    }
    put_reaction(
      &self.conn,
      chat_jid,
      msg_id,
      sender_jid.unwrap_or(""),
      emoji,
      ts_ms,
    )?;
    Ok(true)
  }

  /// Guarda os nossos jids (telefone e `@lid`), trocando os anteriores.
  pub fn set_me(&mut self, jids: &[String]) -> Result<()> {
    let tx = self.conn.transaction()?;
    tx.execute("DELETE FROM me", [])?;
    for jid in jids {
      tx.execute("INSERT OR IGNORE INTO me (jid) VALUES (?1)", params![jid])?;
    }
    tx.commit()?;
    Ok(())
  }

  pub fn is_me(&self, jid: &str) -> Result<bool> {
    Ok(
      self
        .conn
        .query_row("SELECT 1 FROM me WHERE jid = ?1", params![jid], |_| Ok(()))
        .optional()?
        .is_some(),
    )
  }

  /// Atualiza `last_msg_ts` só se `ts` for mais novo (preview fica com a mensagem mais nova).
  fn touch_chat(&self, chat_jid: &str, ts: i64, preview: Option<&str>) -> Result<()> {
    self.conn.execute(
      "UPDATE chats SET last_msg_ts = ?2, last_msg_preview = ?3
       WHERE jid = ?1 AND (last_msg_ts IS NULL OR last_msg_ts <= ?2)",
      params![chat_jid, ts, preview],
    )?;
    Ok(())
  }

  /// Insere a mensagem (idempotente). Devolve `true` se ela era nova.
  ///
  /// Mensagem nova recebida e não lida incrementa `unread_count` do chat.
  pub fn insert_message(&self, msg: &Message) -> Result<bool> {
    self.upsert_chat(&ChatMeta {
      jid: msg.chat_jid.clone(),
      is_group: msg.chat_jid.ends_with("@g.us"),
      ..Default::default()
    })?;
    let inserted = insert_row(&self.conn, msg)?;
    if inserted {
      self.touch_chat(&msg.chat_jid, msg.ts, Some(&self.named_preview(msg)?))?;
      if !msg.from_me && !msg.is_read {
        self.conn.execute(
          "UPDATE chats SET unread_count = unread_count + 1 WHERE jid = ?1",
          params![msg.chat_jid],
        )?;
      }
    }
    Ok(inserted)
  }

  /// Grava um aviso da conversa (idempotente). Não mexe em prévia, ordem nem não lidas.
  /// Devolve `true` se era novo.
  pub fn insert_notice(&self, msg: &Message) -> Result<bool> {
    insert_row(&self.conn, msg)
  }

  /// Grava um chat da sincronização inicial com suas mensagens recentes.
  ///
  /// O contador vem do WhatsApp (`meta.unread_count`), então as inserções não o incrementam.
  ///
  /// `hidden_id`: mensagem que fica guardada sem aparecer (só se ainda não existia; uma
  /// que já aparece nunca é escondida).
  pub fn import_history_chat(
    &mut self,
    meta: &ChatMeta,
    last_ts: Option<i64>,
    msgs: &[Message],
    hidden_id: Option<&str>,
  ) -> Result<()> {
    let newest = msgs.iter().max_by_key(|m| m.ts);
    let newest_preview = newest.map(|m| self.named_preview(m)).transpose()?;
    let tx = self.conn.transaction()?;
    upsert_chat(&tx, meta)?;
    for m in msgs {
      if insert_row(&tx, m)? && hidden_id == Some(m.id.as_str()) {
        tx.execute(
          "UPDATE messages SET hidden = 1 WHERE chat_jid = ?1 AND id = ?2",
          params![m.chat_jid, m.id],
        )?;
      }
    }
    if let Some(ts) = newest.map(|m| m.ts).or(last_ts) {
      tx.execute(
        "UPDATE chats SET last_msg_ts = ?2, last_msg_preview = COALESCE(?3, last_msg_preview)
         WHERE jid = ?1 AND (last_msg_ts IS NULL OR last_msg_ts <= ?2)",
        params![meta.jid, ts, newest_preview],
      )?;
    }
    tx.commit()?;
    Ok(())
  }

  /// Reflete no banco uma ação já feita no WhatsApp.
  pub fn apply_action(&self, chat_jid: &str, action: ChatAction) -> Result<()> {
    let mut meta = ChatMeta {
      jid: chat_jid.to_string(),
      ..Default::default()
    };
    match action {
      // Só no app: não vai ao celular, e vale por cima do que vier de lá.
      ChatAction::Archive(archived) => {
        self.conn.execute(
          "UPDATE chats SET archived_app = ?2 WHERE jid = ?1",
          params![chat_jid, archived],
        )?;
        return Ok(());
      }
      ChatAction::Pin(pinned) => meta.pinned = Some(pinned),
      ChatAction::Mute(until) => meta.muted_until = Some(until.unwrap_or(-1)),
      ChatAction::Unmute => meta.muted_until = Some(0),
      ChatAction::MarkUnread => {
        let current = self.get_chat(chat_jid)?.map_or(0, |c| c.unread_count);
        return self.set_unread(chat_jid, current.max(1));
      }
    }
    self.upsert_chat(&meta)
  }

  /// Apaga as mensagens até `upto` (segundos). Apagar (`clear = false`) tira também a
  /// conversa se não sobrar nada; limpar a mantém. Devolve `true` se a conversa saiu.
  pub fn clear_chat(
    &mut self,
    chat_jid: &str,
    upto: i64,
    clear: bool,
    keep_starred: bool,
  ) -> Result<bool> {
    let tx = self.conn.transaction()?;
    let keep = if keep_starred { "AND starred = 0" } else { "" };
    tx.execute(
      &format!(
        "DELETE FROM media WHERE chat_jid = ?1 AND (msg_id IN
           (SELECT id FROM messages WHERE chat_jid = ?1 AND ts <= ?2 {keep})
           OR msg_id IN (SELECT id || '{SOUND_SUFFIX}' FROM messages
             WHERE chat_jid = ?1 AND ts <= ?2 {keep}))"
      ),
      params![chat_jid, upto],
    )?;
    tx.execute(
      &format!(
        "DELETE FROM reactions WHERE chat_jid = ?1 AND msg_id IN
           (SELECT id FROM messages WHERE chat_jid = ?1 AND ts <= ?2 {keep})"
      ),
      params![chat_jid, upto],
    )?;
    tx.execute(
      &format!("DELETE FROM messages WHERE chat_jid = ?1 AND ts <= ?2 {keep}"),
      params![chat_jid, upto],
    )?;
    let left: i64 = tx.query_row(
      "SELECT COUNT(*) FROM messages WHERE chat_jid = ?1",
      params![chat_jid],
      |r| r.get(0),
    )?;
    let removed = !clear && left == 0;
    if removed {
      tx.execute("DELETE FROM chats WHERE jid = ?1", params![chat_jid])?;
    } else {
      // O que sobrou define contador e prévia.
      tx.execute(
        "UPDATE chats SET unread_count = (SELECT COUNT(*) FROM messages
           WHERE chat_jid = ?1 AND from_me = 0 AND is_read = 0)
         WHERE jid = ?1",
        params![chat_jid],
      )?;
    }
    tx.commit()?;
    if !removed {
      self.refresh_preview(chat_jid)?;
    }
    Ok(removed)
  }

  /// Exclui a conversa só no app: sai da lista e as mensagens até agora deixam de aparecer,
  /// mas continuam no banco. Volta, só com as novas, quando chegar outra mensagem.
  pub fn delete_chat_app(&self, chat_jid: &str) -> Result<()> {
    self.conn.execute(
      "UPDATE chats SET unread_count = 0,
         deleted_ts = MAX(COALESCE(last_msg_ts, 0),
           COALESCE((SELECT MAX(ts) FROM messages WHERE chat_jid = ?1), 0))
       WHERE jid = ?1",
      params![chat_jid],
    )?;
    Ok(())
  }

  /// Arquivamento feito no celular. Arquivar lá vale também aqui (por cima da escolha do
  /// app); desarquivar lá não mexe numa conversa arquivada aqui.
  pub fn set_phone_archived(&self, chat_jid: &str, archived: bool) -> Result<()> {
    self.conn.execute(
      "UPDATE chats SET archived = ?2,
         archived_app = CASE WHEN ?2 THEN NULL ELSE archived_app END
       WHERE jid = ?1",
      params![chat_jid, archived],
    )?;
    Ok(())
  }

  /// O chat do app para um jid vindo do WhatsApp: o próprio, se existe; senão o do outro
  /// lado do mapa `@lid` <-> telefone (o celular nem sempre usa o mesmo); senão `None`.
  pub fn existing_chat(&self, jid: &str) -> Result<Option<String>> {
    Ok(
      self
        .conn
        .query_row(
          "SELECT jid FROM chats WHERE jid = ?1
           UNION ALL
           SELECT c.jid FROM lid_map m JOIN chats c ON c.jid = m.lid WHERE m.pn = ?1
           UNION ALL
           SELECT c.jid FROM lid_map m JOIN chats c ON c.jid = m.pn WHERE m.lid = ?1
           LIMIT 1",
          params![jid],
          |r| r.get(0),
        )
        .optional()?,
    )
  }

  pub fn set_unread(&self, chat_jid: &str, count: u32) -> Result<()> {
    self.conn.execute(
      "UPDATE chats SET unread_count = ?2 WHERE jid = ?1",
      params![chat_jid, count],
    )?;
    Ok(())
  }

  /// Mensagens recebidas não lidas, da mais antiga para a mais nova.
  pub fn unread_messages(&self, chat_jid: &str) -> Result<Vec<UnreadMsg>> {
    let mut stmt = self.conn.prepare(&format!(
      "SELECT id, sender_jid FROM messages m
       WHERE m.chat_jid = ?1 AND m.from_me = 0 AND m.is_read = 0 AND {VISIBLE}
       ORDER BY m.ts, m.rowid"
    ))?;
    let rows = stmt.query_map(params![chat_jid], |r| {
      Ok(UnreadMsg {
        id: r.get(0)?,
        sender_jid: r.get(1)?,
      })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  /// Marca tudo como lido. Devolve as mensagens que estavam não lidas.
  pub fn mark_chat_read(&mut self, chat_jid: &str) -> Result<Vec<UnreadMsg>> {
    let unread = self.unread_messages(chat_jid)?;
    let tx = self.conn.transaction()?;
    tx.execute(
      "UPDATE messages SET is_read = 1 WHERE chat_jid = ?1 AND is_read = 0",
      params![chat_jid],
    )?;
    tx.execute(
      "UPDATE chats SET unread_count = 0 WHERE jid = ?1",
      params![chat_jid],
    )?;
    tx.commit()?;
    Ok(unread)
  }

  /// Mensagens lidas em outro aparelho: marca como lidas e recalcula o contador.
  ///
  /// Ler uma mensagem no WhatsApp lê também tudo o que veio antes dela na conversa,
  /// então marca até a mais nova citada no recibo. O contador passa a ser o das
  /// mensagens que chegaram depois dela: as anteriores, guardadas aqui ou não, já
  /// foram lidas.
  pub fn mark_messages_read(&mut self, chat_jid: &str, ids: &[String]) -> Result<()> {
    let tx = self.conn.transaction()?;
    let mut upto: Option<i64> = None;
    for id in ids {
      let ts: Option<i64> = tx
        .query_row(
          "SELECT ts FROM messages WHERE chat_jid = ?1 AND id = ?2",
          params![chat_jid, id],
          |r| r.get(0),
        )
        .optional()?;
      upto = upto.max(ts);
    }
    let Some(upto) = upto else {
      return Ok(());
    };
    tx.execute(
      "UPDATE messages SET is_read = 1 WHERE chat_jid = ?1 AND ts <= ?2 AND is_read = 0",
      params![chat_jid, upto],
    )?;
    tx.execute(
      "UPDATE chats SET unread_count = MIN(unread_count, (
         SELECT COUNT(*) FROM messages
         WHERE chat_jid = ?1 AND from_me = 0 AND is_read = 0 AND ts > ?2))
       WHERE jid = ?1",
      params![chat_jid, upto],
    )?;
    tx.commit()?;
    Ok(())
  }

  /// Conversas que têm alguma destas mensagens ainda não lida.
  pub fn chats_with_unread_ids(&self, ids: &[String]) -> Result<Vec<String>> {
    let mut stmt = self
      .conn
      .prepare("SELECT DISTINCT chat_jid FROM messages WHERE id = ?1 AND is_read = 0")?;
    let mut chats: Vec<String> = Vec::new();
    for id in ids {
      for jid in stmt.query_map(params![id], |r| r.get(0))? {
        let jid = jid?;
        if !chats.contains(&jid) {
          chats.push(jid);
        }
      }
    }
    Ok(chats)
  }

  /// Atualiza o status de mensagens enviadas, sem regredir (read > delivered > sent).
  pub fn set_status(
    &self,
    chat_jid: &str,
    ids: &[String],
    status: MsgStatus,
  ) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    for id in ids {
      let current: Option<Option<String>> = self
        .conn
        .query_row(
          "SELECT status FROM messages WHERE chat_jid = ?1 AND id = ?2 AND from_me = 1",
          params![chat_jid, id],
          |r| r.get(0),
        )
        .optional()?;
      let Some(current) = current else { continue };
      if current
        .as_deref()
        .and_then(MsgStatus::parse)
        .is_some_and(|c| c >= status)
      {
        continue;
      }
      self.conn.execute(
        "UPDATE messages SET status = ?3 WHERE chat_jid = ?1 AND id = ?2",
        params![chat_jid, id, status.as_str()],
      )?;
      changed.push(id.clone());
    }
    Ok(changed)
  }

  /// Mostra as mensagens guardadas e escondidas da conversa (de vez). Devolve quantas.
  pub fn reveal_hidden(&self, chat_jid: &str) -> Result<usize> {
    Ok(self.conn.execute(
      "UPDATE messages SET hidden = 0 WHERE chat_jid = ?1 AND hidden = 1",
      params![chat_jid],
    )?)
  }

  /// Mensagem mais antiga guardada da conversa (ponto de partida para pedir as anteriores).
  /// Numa conversa excluída no app não há: o que veio antes da exclusão não aparece mais.
  pub fn oldest_message(&self, chat_jid: &str) -> Result<Option<Message>> {
    Ok(
      self
        .conn
        .query_row(
          &format!(
            "{} WHERE m.chat_jid = ?1 AND m.kind <> 'notice'
               AND NOT EXISTS (SELECT 1 FROM chats del WHERE del.jid = ?1 AND del.deleted_ts IS NOT NULL)
             ORDER BY m.ts ASC, m.rowid ASC LIMIT 1",
            msg_select()
          ),
          params![chat_jid],
          message_from_row,
        )
        .optional()?,
    )
  }

  pub fn get_message(&self, chat_jid: &str, id: &str) -> Result<Option<Message>> {
    let mut msg = self
      .conn
      .query_row(
        &format!("{} WHERE m.chat_jid = ?1 AND m.id = ?2", msg_select()),
        params![chat_jid, id],
        message_from_row,
      )
      .optional()?;
    if let Some(m) = &mut msg {
      self.name_mentions(std::slice::from_mut(m))?;
      self.attach_reactions(std::slice::from_mut(m))?;
    }
    Ok(msg)
  }

  /// Devolve `true` se a mensagem existe.
  pub fn set_starred(&self, chat_jid: &str, id: &str, starred: bool) -> Result<bool> {
    Ok(
      self.conn.execute(
        "UPDATE messages SET starred = ?3 WHERE chat_jid = ?1 AND id = ?2",
        params![chat_jid, id, starred],
      )? > 0,
    )
  }

  /// Texto novo de uma mensagem editada por quem mandou (texto ou legenda). Devolve `true`
  /// se a mensagem existe e ainda não foi apagada.
  pub fn set_edited(&self, chat_jid: &str, id: &str, body: &str) -> Result<bool> {
    let n = self.conn.execute(
      "UPDATE messages SET body = ?3, edited = 1
       WHERE chat_jid = ?1 AND id = ?2 AND kind <> 'revoked'",
      params![chat_jid, id, body],
    )?;
    if n > 0 {
      self.refresh_preview(chat_jid)?;
    }
    Ok(n > 0)
  }

  /// Fixada até `until_ms`; `None` desafixa.
  pub fn set_pinned_until(&self, chat_jid: &str, id: &str, until_ms: Option<i64>) -> Result<bool> {
    Ok(
      self.conn.execute(
        "UPDATE messages SET pinned_until = ?3 WHERE chat_jid = ?1 AND id = ?2",
        params![chat_jid, id, until_ms],
      )? > 0,
    )
  }

  /// Apagada para todos: some o conteúdo (e a mídia), fica o aviso.
  pub fn revoke_message(&mut self, chat_jid: &str, id: &str) -> Result<bool> {
    let tx = self.conn.transaction()?;
    let n = tx.execute(
      "UPDATE messages SET kind = 'revoked', body = NULL, quoted_id = NULL, starred = 0,
         pinned_until = NULL
       WHERE chat_jid = ?1 AND id = ?2",
      params![chat_jid, id],
    )?;
    tx.execute(
      &format!("DELETE FROM media WHERE chat_jid = ?1 AND msg_id IN (?2, ?2 || '{SOUND_SUFFIX}')"),
      params![chat_jid, id],
    )?;
    tx.execute(
      "DELETE FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2",
      params![chat_jid, id],
    )?;
    tx.commit()?;
    if n > 0 {
      self.refresh_preview(chat_jid)?;
    }
    Ok(n > 0)
  }

  /// Apagada só para nós: sai do banco (é o que a pessoa pediu).
  pub fn delete_message(&mut self, chat_jid: &str, id: &str) -> Result<bool> {
    let tx = self.conn.transaction()?;
    let unread: bool = tx
      .query_row(
        "SELECT from_me = 0 AND is_read = 0 FROM messages WHERE chat_jid = ?1 AND id = ?2",
        params![chat_jid, id],
        |r| r.get(0),
      )
      .optional()?
      .unwrap_or(false);
    let n = tx.execute(
      "DELETE FROM messages WHERE chat_jid = ?1 AND id = ?2",
      params![chat_jid, id],
    )?;
    tx.execute(
      &format!("DELETE FROM media WHERE chat_jid = ?1 AND msg_id IN (?2, ?2 || '{SOUND_SUFFIX}')"),
      params![chat_jid, id],
    )?;
    tx.execute(
      "DELETE FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2",
      params![chat_jid, id],
    )?;
    if unread {
      tx.execute(
        "UPDATE chats SET unread_count = MAX(unread_count - 1, 0) WHERE jid = ?1",
        params![chat_jid],
      )?;
    }
    tx.commit()?;
    if n > 0 {
      self.refresh_preview(chat_jid)?;
    }
    Ok(n > 0)
  }

  /// Refaz a prévia a partir da mensagem mais nova que sobrou.
  fn refresh_preview(&self, chat_jid: &str) -> Result<()> {
    let mut last = self
      .conn
      .query_row(
        &format!(
          "{} WHERE m.chat_jid = ?1 AND m.hidden = 0 AND m.kind <> 'notice' AND {VISIBLE}
           ORDER BY m.ts DESC, m.rowid DESC LIMIT 1",
          msg_select()
        ),
        params![chat_jid],
        message_from_row,
      )
      .optional()?;
    if let Some(m) = &mut last {
      self.name_mentions(std::slice::from_mut(m))?;
    }
    self.conn.execute(
      "UPDATE chats SET last_msg_preview = ?2 WHERE jid = ?1",
      params![chat_jid, last.as_ref().map(preview)],
    )?;
    Ok(())
  }

  /// Guarda a referência de download da mídia de uma mensagem (não o arquivo) e a do som,
  /// se for figurinha com som.
  pub fn insert_media(&self, chat_jid: &str, msg_id: &str, m: &MediaRef) -> Result<()> {
    if let Some(sound) = &m.sound {
      self.insert_media(chat_jid, &sound_key(msg_id), sound)?;
    }
    self.conn.execute(
      "INSERT INTO media (chat_jid, msg_id, kind, direct_path, media_key, file_sha256,
         file_enc_sha256, file_length, mimetype, width, height, seconds, file_name)
       VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
       ON CONFLICT(chat_jid, msg_id) DO NOTHING",
      params![
        chat_jid,
        msg_id,
        m.kind.as_str(),
        m.direct_path,
        m.media_key,
        m.file_sha256,
        m.file_enc_sha256,
        m.file_length as i64,
        m.mimetype,
        m.width,
        m.height,
        m.seconds,
        m.file_name,
      ],
    )?;
    Ok(())
  }

  pub fn get_media(&self, chat_jid: &str, msg_id: &str) -> Result<Option<MediaRef>> {
    Ok(
      self
        .conn
        .query_row(
          "SELECT kind, direct_path, media_key, file_sha256, file_enc_sha256, file_length,
             mimetype, width, height, seconds, file_name
           FROM media WHERE chat_jid = ?1 AND msg_id = ?2",
          params![chat_jid, msg_id],
          |r| {
            let kind: String = r.get(0)?;
            let len: i64 = r.get(5)?;
            Ok(MediaRef {
              kind: MessageKind::parse(&kind),
              direct_path: r.get(1)?,
              media_key: r.get(2)?,
              file_sha256: r.get(3)?,
              file_enc_sha256: r.get(4)?,
              file_length: u64::try_from(len).unwrap_or(0),
              mimetype: r.get(6)?,
              width: r.get(7)?,
              height: r.get(8)?,
              seconds: r.get(9)?,
              file_name: r.get(10)?,
              sound: None,
            })
          },
        )
        .optional()?,
    )
  }

  /// Tarefa única ainda não feita (criada por migração).
  pub fn has_pending_task(&self, name: &str) -> Result<bool> {
    Ok(
      self
        .conn
        .query_row(
          "SELECT 1 FROM pending_tasks WHERE name = ?1",
          params![name],
          |_| Ok(()),
        )
        .optional()?
        .is_some(),
    )
  }

  pub fn count_agenda_names(&self) -> Result<u32> {
    Ok(self.conn.query_row(
      "SELECT COUNT(*) FROM contacts WHERE contact_name IS NOT NULL",
      [],
      |r| r.get(0),
    )?)
  }

  pub fn finish_pending_task(&self, name: &str) -> Result<()> {
    self
      .conn
      .execute("DELETE FROM pending_tasks WHERE name = ?1", params![name])?;
    Ok(())
  }

  /// Grava nomes de uma pessoa; campos `None` não apagam os salvos.
  pub fn upsert_contact(&self, c: &Contact) -> Result<()> {
    self.conn.execute(
      "INSERT INTO contacts (jid, contact_name, push_name) VALUES (?1, ?2, ?3)
       ON CONFLICT(jid) DO UPDATE SET
         contact_name = COALESCE(excluded.contact_name, contacts.contact_name),
         push_name    = COALESCE(excluded.push_name, contacts.push_name)",
      params![c.jid, c.contact_name, c.push_name],
    )?;
    Ok(())
  }

  /// Liga um `@lid` ao jid de telefone. Devolve `true` se mudou algo.
  pub fn set_lid_map(&self, lid: &str, pn: &str) -> Result<bool> {
    let n = self.conn.execute(
      "INSERT INTO lid_map (lid, pn) VALUES (?1, ?2)
       ON CONFLICT(lid) DO UPDATE SET pn = excluded.pn WHERE lid_map.pn <> excluded.pn",
      params![lid, pn],
    )?;
    Ok(n > 0)
  }

  /// Conversa individual com a pessoa (pelo `@lid` ou pelo telefone): a que já existe, por
  /// qualquer um dos dois jids, ou uma ainda vazia (não gravada), de preferência pelo `@lid`,
  /// que é como o WhatsApp entrega as conversas novas.
  pub fn chat_for_person(&self, jid: &str) -> Result<ChatSummary> {
    let mut lids: Vec<String> = Vec::new();
    let pn: Option<String> = if jid.ends_with("@lid") {
      lids.push(jid.to_string());
      self
        .conn
        .query_row("SELECT pn FROM lid_map WHERE lid = ?1", params![jid], |r| {
          r.get(0)
        })
        .optional()?
    } else {
      let mut stmt = self.conn.prepare("SELECT lid FROM lid_map WHERE pn = ?1")?;
      for lid in stmt.query_map(params![jid], |r| r.get(0))? {
        lids.push(lid?);
      }
      Some(jid.to_string())
    };
    for candidate in lids.iter().chain(pn.iter()) {
      if let Some(chat) = self.get_chat(candidate)? {
        return Ok(chat);
      }
    }
    let target = lids.first().cloned().unwrap_or_else(|| jid.to_string());
    let sql = CHAT_SELECT.replace(
      "FROM chats c",
      "FROM (SELECT ?1 AS jid, NULL AS name, 0 AS is_group, 0 AS unread_count,
               NULL AS last_msg_ts, NULL AS last_msg_preview, 0 AS archived,
               NULL AS archived_app, 0 AS pinned, NULL AS muted_until, NULL AS deleted_ts) c",
    );
    Ok(self.conn.query_row(&sql, params![target], chat_from_row)?)
  }

  /// Contatos salvos na agenda do celular, cada um como a conversa com ele: a que já existe
  /// ou uma ainda vazia (não gravada), como em [`Self::chat_for_person`]; e os grupos.
  /// Conversa excluída no app volta como vazia (o que havia nela continua escondido). Em
  /// ordem de nome.
  pub fn contacts(&self) -> Result<Vec<ChatSummary>> {
    let mut stmt = self.conn.prepare(
      "SELECT jid FROM contacts
       WHERE contact_name IS NOT NULL AND jid LIKE '%@s.whatsapp.net'
         AND jid NOT IN (SELECT jid FROM me)",
    )?;
    let jids = stmt
      .query_map([], |r| r.get::<_, String>(0))?
      .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut groups = self
      .conn
      .prepare("SELECT jid FROM chats WHERE is_group = 1 AND jid LIKE '%@g.us'")?;
    let groups = groups
      .query_map([], |r| r.get::<_, String>(0))?
      .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(jids.len() + groups.len());
    for group in groups {
      out.extend(self.get_chat(&group)?);
    }
    for chat in &mut out {
      blank_if_deleted(chat);
    }
    for jid in jids {
      let mut chat = self.chat_for_person(&jid)?;
      blank_if_deleted(&mut chat);
      out.push(chat);
    }
    out.sort_by_cached_key(|c| fold(c.name.as_deref().unwrap_or("")));
    Ok(out)
  }

  /// `@lid` (conversas individuais e remetentes em grupos) sem telefone conhecido.
  pub fn unmapped_lids(&self) -> Result<Vec<String>> {
    let mut stmt = self.conn.prepare(
      "SELECT jid FROM chats WHERE jid LIKE '%@lid'
       UNION
       SELECT DISTINCT sender_jid FROM messages WHERE sender_jid LIKE '%@lid'
       EXCEPT
       SELECT lid FROM lid_map",
    )?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  /// Grupos ainda sem nome.
  pub fn untitled_groups(&self) -> Result<Vec<String>> {
    let mut stmt = self
      .conn
      .prepare("SELECT jid FROM chats WHERE name IS NULL AND jid LIKE '%@g.us'")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
  }

  /// Chats cujo nome depende dos nomes de `jid` (ele mesmo e o outro lado do mapa).
  pub fn chats_of_person(&self, jid: &str) -> Result<Vec<ChatSummary>> {
    let mut stmt = self.conn.prepare(&format!(
      "{CHAT_SELECT}
       WHERE c.jid = ?1
          OR c.jid IN (SELECT lid FROM lid_map WHERE pn = ?1)
          OR c.jid IN (SELECT pn FROM lid_map WHERE lid = ?1)"
    ))?;
    let rows = stmt.query_map(params![jid], chat_from_row)?;
    self.name_senders(rows.collect::<rusqlite::Result<_>>()?)
  }

  /// Preenche `last_sender` dos grupos com o nome de exibição de quem mandou.
  fn name_senders(&self, mut chats: Vec<ChatSummary>) -> Result<Vec<ChatSummary>> {
    for c in &mut chats {
      c.last_sender = match c.last_sender_jid.take().as_deref() {
        None => None,
        Some("") => Some("Você".into()),
        Some(jid) => self.person_name(jid)?,
      };
    }
    Ok(chats)
  }

  /// Nome de exibição de uma pessoa: agenda, apelido ou `+telefone`.
  pub fn person_name(&self, jid: &str) -> Result<Option<String>> {
    Ok(
      self
        .conn
        .query_row(
          &format!(
            "SELECT {}
             FROM (SELECT ?1 AS jid) m
             LEFT JOIN lid_map sm ON sm.lid = m.jid
             LEFT JOIN contacts sd ON sd.jid = m.jid
             LEFT JOIN contacts sp ON sp.jid = sm.pn",
            sender_name_sql("m.jid")
          ),
          params![jid],
          |r| Ok(display_name(r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .flatten(),
    )
  }

  pub fn get_chat(&self, jid: &str) -> Result<Option<ChatSummary>> {
    let chat = self
      .conn
      .query_row(
        &format!("{CHAT_SELECT} WHERE c.jid = ?1"),
        params![jid],
        chat_from_row,
      )
      .optional()?;
    Ok(self.name_senders(chat.into_iter().collect())?.pop())
  }

  /// Fixados primeiro, depois por atividade, do mais recente; `before_ts` pagina.
  pub fn list_chats(&self, limit: u32, before_ts: Option<i64>) -> Result<Vec<ChatSummary>> {
    let mut stmt = self.conn.prepare(&format!(
      "{CHAT_SELECT}
       WHERE (?1 IS NULL OR c.last_msg_ts < ?1) AND NOT {CHAT_DELETED}
       ORDER BY c.pinned DESC, c.last_msg_ts IS NULL, c.last_msg_ts DESC
       LIMIT ?2"
    ))?;
    let rows = stmt.query_map(params![before_ts, limit], chat_from_row)?;
    self.name_senders(rows.collect::<rusqlite::Result<_>>()?)
  }

  /// Últimas `limit` mensagens antes de `before` (exclusivo), em ordem cronológica.
  pub fn last_messages(
    &self,
    chat_jid: &str,
    limit: u32,
    before: Option<i64>,
  ) -> Result<Vec<Message>> {
    let mut stmt = self.conn.prepare(&format!(
      "{} WHERE m.chat_jid = ?1 AND m.hidden = 0 AND {VISIBLE} AND (?2 IS NULL OR m.ts < ?2)
       ORDER BY m.ts DESC, m.rowid DESC
       LIMIT ?3",
      msg_select()
    ))?;
    let rows = stmt.query_map(params![chat_jid, before, limit], message_from_row)?;
    let mut msgs = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    msgs.reverse();
    self.name_mentions(&mut msgs)?;
    self.attach_reactions(&mut msgs)?;
    Ok(msgs)
  }

  /// Conversas cujo nome (ou telefone, para números) contém `query`, sem ligar para
  /// maiúsculas nem acentos. Mesma ordem da lista.
  pub fn search_chats(&self, query: &str, limit: usize) -> Result<Vec<ChatSummary>> {
    let needle = fold(query.trim());
    let digits: String = needle.chars().filter(char::is_ascii_digit).collect();
    // Só número (com espaço, traço, +): procura também no telefone.
    let by_phone = digits.len() >= 3
      && needle
        .chars()
        .all(|c| c.is_ascii_digit() || " +-()".contains(c));
    // Também os contatos da agenda que ainda não têm conversa, depois das conversas.
    let mut all = self.list_chats(u32::MAX, None)?;
    let known: HashSet<String> = all.iter().map(|c| c.jid.clone()).collect();
    all.extend(
      self
        .contacts()?
        .into_iter()
        .filter(|c| !known.contains(&c.jid)),
    );
    Ok(
      all
        .into_iter()
        .filter(|c| {
          c.name.as_deref().is_some_and(|n| fold(n).contains(&needle))
            || (by_phone && c.phone.as_deref().is_some_and(|p| p.contains(&digits)))
        })
        .take(limit)
        .collect(),
    )
  }

  /// Mensagens com `query` no texto (ou na legenda), da mais nova para a mais antiga,
  /// sem ligar para maiúsculas nem acentos. Só as que aparecem na conversa.
  pub fn search_messages(&self, query: &str, limit: u32) -> Result<Vec<Message>> {
    let mut stmt = self.conn.prepare(&format!(
      "{} WHERE m.hidden = 0 AND {VISIBLE} AND m.kind NOT IN ('revoked', 'notice') AND m.body IS NOT NULL
         AND instr(fold(m.body), ?1) > 0
       ORDER BY m.ts DESC, m.rowid DESC
       LIMIT ?2",
      msg_select()
    ))?;
    let rows = stmt.query_map(params![fold(query.trim()), limit], message_from_row)?;
    let mut msgs = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    self.name_mentions(&mut msgs)?;
    Ok(msgs)
  }

  /// Primeira (mais antiga) mensagem recebida não lida.
  pub fn first_unread(&self, chat_jid: &str) -> Result<Option<Message>> {
    Ok(
      self
        .conn
        .query_row(
          &format!(
            "{} WHERE m.chat_jid = ?1 AND m.from_me = 0 AND m.is_read = 0 AND {VISIBLE}
             ORDER BY m.ts ASC, m.rowid ASC
             LIMIT 1",
            msg_select()
          ),
          params![chat_jid],
          message_from_row,
        )
        .optional()?,
    )
  }

  /// Quantas mensagens existem a partir de `ts` (inclusive), para cobrir todas as não lidas.
  pub fn count_since(&self, chat_jid: &str, ts: i64) -> Result<u32> {
    Ok(self.conn.query_row(
      &format!(
        "SELECT COUNT(*) FROM messages m
         WHERE m.chat_jid = ?1 AND m.hidden = 0 AND {VISIBLE} AND m.ts >= ?2"
      ),
      params![chat_jid, ts],
      |r| r.get(0),
    )?)
  }

  /// Força a gravação do WAL no arquivo principal (desligamento limpo).
  pub fn checkpoint(&self) -> Result<()> {
    self
      .conn
      .pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
    Ok(())
  }
}

fn upsert_chat(conn: &Connection, meta: &ChatMeta) -> Result<()> {
  conn.execute(
    "INSERT INTO chats (jid, name, is_group, unread_count, archived, pinned, muted_until)
     VALUES (?1, ?2, ?3, COALESCE(?4, 0), COALESCE(?5, 0), COALESCE(?6, 0), ?7)
     ON CONFLICT(jid) DO UPDATE SET
       name         = COALESCE(excluded.name, chats.name),
       is_group     = MAX(chats.is_group, excluded.is_group),
       unread_count = COALESCE(?4, chats.unread_count),
       archived     = COALESCE(?5, chats.archived),
       pinned       = COALESCE(?6, chats.pinned),
       muted_until  = COALESCE(?7, chats.muted_until)",
    params![
      meta.jid,
      meta.name,
      meta.is_group,
      meta.unread_count,
      meta.archived,
      meta.pinned,
      meta.muted_until
    ],
  )?;
  Ok(())
}

/// Insere a linha da mensagem; `false` se ela já existia.
fn insert_row(conn: &Connection, m: &Message) -> Result<bool> {
  let n = conn.execute(
    "INSERT INTO messages
       (id, chat_jid, sender_jid, from_me, ts, kind, body, quoted_id, status, is_read, mentions)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
     ON CONFLICT(chat_jid, id) DO NOTHING",
    params![
      m.id,
      m.chat_jid,
      m.sender_jid,
      m.from_me,
      m.ts,
      m.kind.as_str(),
      m.body,
      m.quoted_id,
      m.status.map(MsgStatus::as_str),
      m.is_read,
      (!m.mentions.is_empty()).then(|| {
        m.mentions
          .iter()
          .map(|x| x.jid.as_str())
          .collect::<Vec<_>>()
          .join(" ")
      }),
    ],
  )?;
  // Reações que vieram junto (histórico).
  for r in &m.reactions {
    put_reaction(
      conn,
      &m.chat_jid,
      &m.id,
      r.sender_jid.as_deref().unwrap_or(""),
      &r.emoji,
      r.ts_ms,
    )?;
  }
  Ok(n == 1)
}

/// Grava a reação se for mais nova que a guardada; `emoji` vazio a tira.
fn put_reaction(
  conn: &Connection,
  chat_jid: &str,
  msg_id: &str,
  sender: &str,
  emoji: &str,
  ts_ms: i64,
) -> Result<()> {
  let newer = conn
    .query_row(
      "SELECT ts_ms FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2 AND sender_jid = ?3",
      params![chat_jid, msg_id, sender],
      |r| r.get::<_, i64>(0),
    )
    .optional()?
    .is_none_or(|old| ts_ms >= old);
  if !newer {
    return Ok(());
  }
  if emoji.is_empty() {
    conn.execute(
      "DELETE FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2 AND sender_jid = ?3",
      params![chat_jid, msg_id, sender],
    )?;
  } else {
    conn.execute(
      "INSERT INTO reactions (chat_jid, msg_id, sender_jid, emoji, ts_ms)
       VALUES (?1, ?2, ?3, ?4, ?5)
       ON CONFLICT(chat_jid, msg_id, sender_jid) DO UPDATE SET
         emoji = excluded.emoji, ts_ms = excluded.ts_ms",
      params![chat_jid, msg_id, sender, emoji, ts_ms],
    )?;
  }
  Ok(())
}

/// Conversa excluída no app sem mensagem nova desde então (`c` = chats).
const CHAT_DELETED: &str =
  "(c.deleted_ts IS NOT NULL AND COALESCE(c.last_msg_ts, 0) <= c.deleted_ts)";

/// A mensagem (`m`) aparece: não é de antes de a conversa ser excluída no app.
const VISIBLE: &str =
  "NOT EXISTS (SELECT 1 FROM chats del WHERE del.jid = m.chat_jid AND m.ts <= del.deleted_ts)";

// Nome de conversa individual: agenda (pelo telefone, senão pelo próprio jid), depois
// apelido (o do jid da conversa é o mais recente), depois o que veio do histórico.
const CHAT_SELECT: &str = "SELECT c.jid,
     CASE WHEN c.is_group THEN c.name
          ELSE COALESCE(pc.contact_name, dc.contact_name, dc.push_name, pc.push_name, c.name)
     END,
     COALESCE(lm.pn, CASE WHEN c.jid LIKE '%@s.whatsapp.net' THEN c.jid END),
     c.is_group, c.unread_count, c.last_msg_ts, c.last_msg_preview,
     COALESCE(c.archived_app, c.archived), c.pinned,
     (SELECT CASE WHEN lm2.from_me THEN lm2.status END FROM messages lm2
       WHERE lm2.chat_jid = c.jid AND lm2.kind <> 'notice' ORDER BY lm2.ts DESC, lm2.rowid DESC LIMIT 1),
     CASE WHEN c.is_group THEN
       (SELECT CASE WHEN lm3.from_me THEN '' ELSE lm3.sender_jid END FROM messages lm3
         WHERE lm3.chat_jid = c.jid AND lm3.kind <> 'notice' ORDER BY lm3.ts DESC, lm3.rowid DESC LIMIT 1)
     END,
     c.muted_until,
     c.deleted_ts IS NOT NULL AND COALESCE(c.last_msg_ts, 0) <= c.deleted_ts
   FROM chats c
   LEFT JOIN lid_map lm ON lm.lid = c.jid
   LEFT JOIN contacts dc ON dc.jid = c.jid
   LEFT JOIN contacts pc ON pc.jid = lm.pn";

/// Duas colunas: nome (mesma precedência de [`CHAT_SELECT`]) e jid de telefone, para
/// [`display_name`]. Espera os joins `sm` (lid_map), `sd` (contato do jid) e `sp`
/// (contato do telefone).
fn sender_name_sql(jid: &str) -> String {
  format!(
    "COALESCE(sp.contact_name, sd.contact_name, sd.push_name, sp.push_name),
     COALESCE(sm.pn, CASE WHEN {jid} LIKE '%@s.whatsapp.net' THEN {jid} END)"
  )
}

/// Nome de exibição; sem nome, `+telefone` quando conhecido.
fn display_name(name: Option<String>, pn: Option<String>) -> Option<String> {
  name.or_else(|| pn.map(|p| format!("+{}", jid_user(&p))))
}

/// O som da figurinha com som fica na tabela `media` como outra mídia, com esta chave (os ids
/// do WhatsApp não têm `:`).
const SOUND_SUFFIX: &str = ":som";

pub fn sound_key(msg_id: &str) -> String {
  format!("{msg_id}{SOUND_SUFFIX}")
}

fn msg_select() -> String {
  format!(
    "SELECT m.id, m.chat_jid, m.sender_jid, m.from_me, m.ts, m.kind, m.body, m.quoted_id,
       m.status, m.is_read, {},
       md.msg_id IS NOT NULL, md.mimetype, md.width, md.height, md.file_length, md.seconds, md.file_name,
       m.starred, m.pinned_until, m.mentions, m.edited, snd.msg_id IS NOT NULL
     FROM messages m
     LEFT JOIN media md ON md.chat_jid = m.chat_jid AND md.msg_id = m.id
     LEFT JOIN media snd ON snd.chat_jid = m.chat_jid AND snd.msg_id = m.id || '{SOUND_SUFFIX}'
     LEFT JOIN lid_map sm ON sm.lid = m.sender_jid
     LEFT JOIN contacts sd ON sd.jid = m.sender_jid
     LEFT JOIN contacts sp ON sp.jid = sm.pn",
    sender_name_sql("m.sender_jid")
  )
}

/// Minúsculas e sem acento (letras latinas), para comparar na busca.
pub fn fold(text: &str) -> String {
  text
    .chars()
    .flat_map(char::to_lowercase)
    .map(|c| match c {
      'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => 'a',
      'é' | 'è' | 'ê' | 'ë' => 'e',
      'í' | 'ì' | 'î' | 'ï' => 'i',
      'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
      'ú' | 'ù' | 'û' | 'ü' => 'u',
      'ç' => 'c',
      'ñ' => 'n',
      'ý' | 'ÿ' => 'y',
      other => other,
    })
    .collect()
}

/// Conversa excluída no app, como contato: vazia (o que havia nela continua escondido).
fn blank_if_deleted(chat: &mut ChatSummary) {
  if chat.deleted {
    chat.deleted = false;
    chat.unread_count = 0;
    chat.last_msg_ts = None;
    chat.last_msg_preview = None;
    chat.last_status = None;
    chat.last_sender = None;
  }
}

/// Parte antes do `@` (os dígitos do telefone num jid `@s.whatsapp.net`).
fn jid_user(jid: &str) -> &str {
  jid.split_once('@').map_or(jid, |(user, _)| user)
}

fn chat_from_row(r: &Row<'_>) -> rusqlite::Result<ChatSummary> {
  let pn: Option<String> = r.get(2)?;
  Ok(ChatSummary {
    jid: r.get(0)?,
    name: r.get(1)?,
    phone: pn.as_deref().map(|p| jid_user(p).to_string()),
    is_group: r.get(3)?,
    unread_count: r.get(4)?,
    last_msg_ts: r.get(5)?,
    last_msg_preview: r.get(6)?,
    archived: r.get(7)?,
    pinned: r.get(8)?,
    last_status: r
      .get::<_, Option<String>>(9)?
      .as_deref()
      .and_then(MsgStatus::parse),
    last_sender: None,
    last_sender_jid: r.get(10)?,
    muted: is_muted(r.get(11)?),
    deleted: r.get(12)?,
  })
}

/// `muted_until`: -1 = para sempre; no futuro = silenciada.
fn is_muted(until_ms: Option<i64>) -> bool {
  matches!(until_ms, Some(u) if u == -1 || u > now_ms())
}

fn now_ms() -> i64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_millis() as i64)
    .unwrap_or(0)
}

fn message_from_row(r: &Row<'_>) -> rusqlite::Result<Message> {
  let kind: String = r.get(5)?;
  let status: Option<String> = r.get(8)?;
  Ok(Message {
    id: r.get(0)?,
    chat_jid: r.get(1)?,
    sender_jid: r.get(2)?,
    sender_name: display_name(r.get(10)?, r.get(11)?),
    from_me: r.get(3)?,
    ts: r.get(4)?,
    kind: MessageKind::parse(&kind),
    body: r.get(6)?,
    quoted_id: r.get(7)?,
    status: status.as_deref().and_then(MsgStatus::parse),
    is_read: r.get(9)?,
    media: if r.get(12)? {
      let size: i64 = r.get(16)?;
      Some(MediaInfo {
        size: u64::try_from(size).unwrap_or(0),
        mimetype: r.get(13)?,
        width: r.get(14)?,
        height: r.get(15)?,
        seconds: r.get(17)?,
        file_name: r.get(18)?,
        sound: r.get(23)?,
      })
    } else {
      None
    },
    edited: r.get(22)?,
    starred: r.get(19)?,
    pinned: matches!(r.get::<_, Option<i64>>(20)?, Some(u) if u > now_ms()),
    mentions: r
      .get::<_, Option<String>>(21)?
      .unwrap_or_default()
      .split_whitespace()
      .map(Mention::new)
      .collect(),
    reactions: vec![],
  })
}

/// Troca cada `@usuário` marcado pelo `@Nome` dele.
pub fn with_mention_names(text: &str, mentions: &[Mention]) -> String {
  // Mais longos primeiro, para @123 não trocar o começo de @1234.
  let mut sorted: Vec<&Mention> = mentions.iter().collect();
  sorted.sort_by_key(|m| std::cmp::Reverse(jid_user(&m.jid).len()));
  let mut out = text.to_string();
  for m in sorted {
    if let Some(name) = &m.name {
      out = out.replace(&format!("@{}", jid_user(&m.jid)), &format!("@{name}"));
    }
  }
  out
}

/// Texto curto para a lista de chats (e para a citação de uma resposta).
pub fn preview(msg: &Message) -> String {
  let base = match (msg.kind, msg.body.as_deref()) {
    (MessageKind::Text, Some(b)) => b.to_string(),
    (kind, body) => {
      let tag = match kind {
        MessageKind::Image => "[imagem]",
        MessageKind::Audio => "[áudio]",
        MessageKind::Video => "[vídeo]",
        MessageKind::Doc => "[documento]",
        MessageKind::Sticker => "[figurinha]",
        MessageKind::ViewOnce => "[visualização única]",
        MessageKind::Revoked => "[mensagem apagada]",
        _ => "[mensagem]",
      };
      match body {
        Some(b) if !b.is_empty() => format!("{tag} {b}"),
        _ => tag.to_string(),
      }
    }
  };
  base.chars().take(120).collect()
}

/// Handle assíncrono e clonável para o banco.
#[derive(Clone)]
pub struct Store {
  db: Arc<Mutex<Db>>,
}

impl Store {
  pub fn new(db: Db) -> Self {
    Self {
      db: Arc::new(Mutex::new(db)),
    }
  }

  /// Roda `f` com o banco em uma thread de bloqueio.
  pub async fn run<T, F>(&self, f: F) -> Result<T>
  where
    T: Send + 'static,
    F: FnOnce(&mut Db) -> Result<T> + Send + 'static,
  {
    let db = Arc::clone(&self.db);
    tokio::task::spawn_blocking(move || {
      let mut guard = db
        .lock()
        .map_err(|_| anyhow!("mutex do banco envenenado"))?;
      f(&mut guard)
    })
    .await?
  }
}

#[cfg(test)]
mod tests;
