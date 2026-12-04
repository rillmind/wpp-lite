/**
 * Escala da interface: o `zoom` da raiz (1,5 em telas com mouse; ver `index.css`).
 *
 * Medidas que vêm do navegador em pixels da tela (posição do mouse, `visualViewport`,
 * `innerHeight`) precisam ser divididas por ela antes de virarem CSS, que é multiplicado.
 */
export function uiZoom(): number {
  return parseFloat(getComputedStyle(document.documentElement).zoom) || 1
}
