/** 链路 ID → CSS 变量的统一映射，避免各处散落字符串。 */

import type { LinkId } from './types'

/** 未归属（other）一律中性灰，避免把未知出口伪装成链路 A。 */
export function linkColor(id: LinkId): string {
  if (id === 'other') return 'var(--neutral)'
  return id === 'b' ? 'var(--link-b)' : id === 'c' ? 'var(--link-c)' : 'var(--link-a)'
}

export function linkText(id: LinkId): string {
  if (id === 'other') return 'var(--neutral-text)'
  return id === 'b' ? 'var(--link-b-text)' : id === 'c' ? 'var(--link-c-text)' : 'var(--link-a-text)'
}

export function linkBg(id: LinkId): string {
  if (id === 'other') return 'var(--neutral-bg)'
  return id === 'b' ? 'var(--link-b-bg)' : id === 'c' ? 'var(--link-c-bg)' : 'var(--link-a-bg)'
}

/** 表格/提示中的链路名；未归属时明确写「未归属」。 */
export function linkLabel(id: LinkId): string {
  return id === 'other' ? '未归属' : `链路 ${id.toUpperCase()}`
}
