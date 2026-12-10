# Operação

## Backup

```sh
scripts/backup.sh ~/.local/share/wpp-lite/data ~/backups/wpp-lite   # serviço
scripts/backup.sh ./data ~/backups/wpp-lite                          # docker
```

Copia `whatsapp.db`, `messages.db` e `config.toml`, mantendo os 10 mais recentes. Com o
`sqlite3` instalado a cópia é consistente com o app rodando; sem ele, pare o app antes.

Os bancos não são criptografados: `whatsapp.db` tem as chaves da sessão (com ele dá para usar
a conta como aparelho conectado) e `messages.db` tem as mensagens. Ao subir, o app deixa o
diretório de dados em 0700 e cada arquivo dele em 0600. Guarde os backups com o mesmo cuidado
(criptografados, se saírem da máquina) e prefira disco criptografado no servidor.

## Trocar de número

1. Pare o app e faça backup do diretório de dados.
2. No celular antigo, desconecte o aparelho em **Aparelhos conectados**.
3. Mova `whatsapp.db` e `messages.db` para fora do diretório de dados (guarde, não apague: o
   banco de mensagens é do número antigo).
4. Suba o app e pareie o novo número pelo QR.

## Conexão

A biblioteca reconecta com backoff quando a rede volta; o estado aparece em `/api/status` e no
topo da lista de conversas. Mensagens recebidas com o app parado chegam na reconexão (dentro do
que o servidor do WhatsApp guarda). Parar o app (`docker compose down`, `systemctl --user stop`,
Ctrl+C) grava a fila e fecha a sessão antes de sair.

## API

Tudo em `127.0.0.1`. As rotas exigem `Authorization: Bearer <token>`; só `/api/events` aceita
`?token=` (o `EventSource` do navegador não envia cabeçalhos).

| Rota | |
| --- | --- |
| `GET /healthz` | sem token; `ok` se o processo responde |
| `GET /api/pairing` | `{ state, qr_svg }`, com o QR só enquanto não há celular pareado |
| `GET /api/status` | `{ state, connected }` |
| `GET /api/chats?limit=&before_ts=` | conversas por atividade, com `name` e `phone` |
| `GET /api/search?q=` | busca local (2 a 100 caracteres, sem maiúsculas/acentos): `{ chats, messages }`, até 20 conversas pelo nome/telefone e 50 mensagens pelo texto, mais novas primeiro |
| `GET /api/chats/{jid}/messages?limit=&before=` | últimas mensagens do banco local + `first_unread_id`; a primeira página sempre inclui todas as não lidas. Mensagens com imagem/figurinha trazem `media`. `kind: "notice"` é um aviso da conversa: `body` é um JSON com `type` (`picture`, `subject`, `added`…), quem fez é o remetente e os afetados são as `mentions` |
| `GET /api/chats/{jid}/messages/{id}/media` | baixa a imagem, figurinha, vídeo, áudio ou documento do WhatsApp na hora (`Cache-Control: no-store`; documento sempre como anexo; até 32 MB, vídeo até 100 MB) |
| `GET /api/chats/{jid}/messages/{id}/sound` | o som da figurinha com som (`media.sound` na mensagem), baixado na hora como a mídia |
| `GET /api/chats/{jid}/avatar` | foto de perfil (miniatura), buscada na hora; `204` se não houver |
| `GET /api/chats/{jid}/picture` | a mesma foto em tamanho grande |
| `POST /api/presence/watch` | `{ "jids": [...] }`: passa a receber "online" e "digitando…" destas conversas individuais, até 31 (deixa de acompanhar as outras); chegam como `chat.presence` e `chat.typing` no SSE |
| `POST /api/contacts/resync` | pede ao celular a agenda inteira de novo, como num aparelho recém-pareado (sem mensagens); os nomes chegam depois como `chat.updated` no SSE. `204`, ou `503` sem conexão |
| `POST /api/chats/{jid}/read` | recibos de leitura + marca lido no celular |
| `POST /api/chats/{jid}/action` | `{ "action": "archive" \| "unarchive" \| "pin" \| "unpin" \| "mute" \| "unmute" \| "unread" \| "delete", "hours"? }` (`hours` só em `mute`; sem ele, para sempre). `archive`/`unarchive` e `delete` ficam só no app; `delete` tira a conversa da lista e esconde as mensagens até ali, sem apagar do banco, e ela volta com a próxima mensagem |
| `POST /api/chats/{jid}/send` | `{ "text": "...", "reply_to"? }`, uma mensagem por requisição; `reply_to` cita outra mensagem da conversa |
| `POST /api/chats/{jid}/messages/{id}/action` | `{ "action": "star" \| "unstar" \| "pin" \| "unpin" \| "delete_me" \| "delete_all" \| "report", "days"? }` (`days` 1, 7 ou 30 em `pin`) |
| `POST /api/chats/{jid}/messages/{id}/react` | `{ "emoji": "👍" }`; vazio tira a reação. Manda ao WhatsApp e devolve a mensagem com `reactions` (uma por pessoa; `sender_jid: null` = você) |
| `POST /api/chats/{jid}/messages/{id}/edit` | `{ "text": "..." }`: troca o texto de uma mensagem de texto sua, até 15 minutos depois; devolve a mensagem com `edited: true` |
| `POST /api/chats/{jid}/messages/{id}/forward` | `{ "to": ["jid", …] }`, até 5 conversas |
| `POST /api/chats/{jid}/send-media?name=&caption=&width=&height=&seconds=&voice=&waveform=` | corpo = o arquivo, `Content-Type` = o tipo; até 100 MB. JPEG/PNG vão como imagem, MP4 como vídeo, o resto como documento. Com `voice=true` (Ogg/Opus ou MP4) vai como mensagem de voz; `waveform` = 64 valores de 0 a 100 em hexadecimal |
| `GET /api/events` | SSE: `message.new`, `message.status`, `message.updated`, `message.deleted`, `chat.updated`, `connection.state`, `chat.typing`, `chat.presence` (e `resync`) |

Logs em nível `info` não têm conteúdo de mensagens.

## CI e publicação

`.github/workflows/ci.yml` roda fmt, clippy, testes, lint e build do front, compila a imagem e
faz um teste com ela no ar (API, front e desligamento limpo), tudo em paralelo. Em PR para por aí.
Em push na `main`, se tudo passar, publica `softfrost/wpp-lite:latest` e `:sha-<commit>`; numa tag `v1.2.3`, também `:1.2.3`
e `:1.2`.

No GitHub (Settings → Secrets and variables → Actions): variável `DOCKERHUB_USERNAME` e secret
`DOCKERHUB_TOKEN` (access token do Docker Hub, Read & Write).

A página do repositório no Docker Hub (descrição curta e o texto de `docs/DOCKERHUB.md`) é
atualizada a cada push na `main` quando existe o secret `DOCKERHUB_README_TOKEN`: um access token
do Docker Hub com **Read, Write, Delete** (a API de descrição exige). Sem ele o passo é pulado.

Para gerar a imagem localmente e subir: `docker compose up -d --build`.
