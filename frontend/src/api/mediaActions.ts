import { api } from './client'
import { loadBlob } from './images'
import type { Message } from './types'

// Baixar, enviar (para outro app, pelo menu de compartilhar do sistema) e copiar a mídia de
// uma mensagem. Enviar e copiar imagem só existem em HTTPS (ou localhost): por http o menu
// nem mostra.

const EXT: Record<string, string> = {
  'image/jpeg': 'jpg',
  'image/png': 'png',
  'image/webp': 'webp',
  'image/gif': 'gif',
  'video/mp4': 'mp4',
  'video/webm': 'webm',
  'video/3gpp': '3gp',
  'audio/ogg': 'ogg',
  'audio/mpeg': 'mp3',
  'audio/mp4': 'm4a',
  'audio/aac': 'aac',
  'audio/wav': 'wav',
}

const NAME: Record<string, string> = {
  image: 'imagem',
  sticker: 'figurinha',
  video: 'video',
  audio: 'audio',
}

/** Nome do arquivo: o do documento ou, nas outras mídias, tipo + data e hora da mensagem. */
export function mediaFileName(m: Message, type: string): string {
  if (m.kind === 'doc' && m.media?.file_name) return m.media.file_name
  const d = new Date(m.ts * 1000)
  const p = (n: number) => String(n).padStart(2, '0')
  const stamp = `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}_${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`
  const ext = EXT[type.split(';')[0].trim()] ?? 'bin'
  return `WhatsApp_${NAME[m.kind] ?? 'midia'}_${stamp}.${ext}`
}

async function mediaFile(m: Message): Promise<File> {
  const blob = await loadBlob(api.mediaPath(m.chat_jid, m.id))
  if (!blob) throw new Error('Mídia indisponível')
  return new File([blob], mediaFileName(m, blob.type), { type: blob.type })
}

/** Salva a mídia nos downloads do navegador. */
export async function saveMedia(m: Message): Promise<void> {
  const file = await mediaFile(m)
  const url = URL.createObjectURL(file)
  const a = document.createElement('a')
  a.href = url
  a.download = file.name
  a.click()
  // Dá tempo de o navegador começar a salvar antes de soltar a URL.
  setTimeout(() => URL.revokeObjectURL(url), 60_000)
}

export function canShareMedia(): boolean {
  return window.isSecureContext && typeof navigator.share === 'function' && typeof navigator.canShare === 'function'
}

/** Abre o menu de compartilhar do sistema com o arquivo (outro app, contato, e-mail...). */
export async function shareMedia(m: Message): Promise<void> {
  const file = await mediaFile(m)
  if (!navigator.canShare({ files: [file] })) throw new Error('O navegador não consegue enviar este tipo de arquivo')
  await navigator.share({ files: [file] })
}

export function canCopyImage(): boolean {
  return window.isSecureContext && typeof ClipboardItem !== 'undefined' && typeof navigator.clipboard?.write === 'function'
}

/** Copia a imagem (ou figurinha) como PNG, o formato que a área de transferência aceita. */
export function copyImage(m: Message): Promise<void> {
  // A promessa vai direto no ClipboardItem: o pedido sai ainda dentro do clique, mesmo que a
  // imagem demore a baixar (o Safari exige assim).
  const png = loadBlob(api.mediaPath(m.chat_jid, m.id)).then((blob) => {
    if (!blob) throw new Error('Mídia indisponível')
    return toPng(blob)
  })
  return navigator.clipboard.write([new ClipboardItem({ 'image/png': png })])
}

async function toPng(blob: Blob): Promise<Blob> {
  if (blob.type === 'image/png') return blob
  const bitmap = await createImageBitmap(blob)
  const canvas = document.createElement('canvas')
  canvas.width = bitmap.width
  canvas.height = bitmap.height
  canvas.getContext('2d')?.drawImage(bitmap, 0, 0)
  bitmap.close()
  return new Promise((resolve, reject) =>
    canvas.toBlob((png) => (png ? resolve(png) : reject(new Error('Não foi possível copiar a imagem'))), 'image/png'),
  )
}

/** Cancelar o menu de compartilhar não é erro. */
export function isCancel(e: unknown): boolean {
  return e instanceof DOMException && e.name === 'AbortError'
}
