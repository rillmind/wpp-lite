import { createContext } from 'react'

/** De quem é a foto de perfil (pessoa ou grupo). */
export interface Photo {
  jid: string
  name: string
}

/** Amplia uma foto de perfil; quem mostra é o `App`, para o voltar do celular fechá-la. */
export const OpenPhoto = createContext<(photo: Photo) => void>(() => undefined)
