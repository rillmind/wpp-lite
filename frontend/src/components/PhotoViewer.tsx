import { useEffect } from 'react'
import { api } from '../api/client'
import { useImage } from '../api/images'
import type { Photo } from '../api/photo'

/** Foto de perfil ampliada. Mostra a miniatura (já baixada) até a grande chegar. */
export function PhotoViewer({ photo, onClose }: { photo: Photo; onClose: () => void }) {
  const small = useImage(api.avatarPath(photo.jid), true)
  const full = useImage(api.picturePath(photo.jid), true)
  const shown = full.status === 'ready' ? full : small
  // Em captura e sem propagar: Esc só fecha a foto, não a conversa.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.stopPropagation()
      e.preventDefault()
      onClose()
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [onClose])
  return (
    <div className="lightbox" role="dialog" aria-label={`Foto de ${photo.name}`} onClick={onClose}>
      <span className="lightbox__count">{photo.name}</span>
      {shown.status === 'ready' ? (
        <img className="lightbox__photo" src={shown.url} alt={`Foto de ${photo.name}`} />
      ) : (
        <span className="lightbox__wait">{shown.status === 'loading' ? 'Baixando…' : 'Foto indisponível'}</span>
      )}
    </div>
  )
}
