import { SHORTCUTS } from '../api/keys'
import { Dialog } from './Dialog'

/** Lista dos atalhos de teclado (tecla `?`). */
export function ShortcutsDialog({ onClose }: { onClose: () => void }) {
  return (
    <Dialog title="Atalhos de teclado" onClose={onClose}>
      <div className="shortcuts__list">
      <table className="shortcuts">
        <tbody>
          {SHORTCUTS.map((s) => (
            <tr key={s.what}>
              <td className="shortcuts__keys">
                {s.keys.map((k) => (
                  <kbd key={k}>{k}</kbd>
                ))}
              </td>
              <td>{s.what}</td>
            </tr>
          ))}
        </tbody>
      </table>
      </div>
      <p className="shortcuts__note">
        Valem fora da caixa de mensagem. Com o Vimium, desative-o neste site (ou só estas teclas) para elas
        chegarem ao app.
      </p>
      <div className="dialog__actions">
        <button type="button" className="btn btn--primary" onClick={onClose} autoFocus>
          Fechar
        </button>
      </div>
    </Dialog>
  )
}
