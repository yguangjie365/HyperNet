/** 链路 ID → CSS 变量的统一映射，避免各处散落字符串。 */

import type { LinkId } from './types'

export function linkColor(id: LinkId): string {
  return id === 'b' ? 'var(--link-b)' : id === 'c' ? 'var(--link-c)' : 'var(--link-a)'
}

export function linkText(id: LinkId): string {
  return id === 'b' ? 'var(--link-b-text)' : id === 'c' ? 'var(--link-c-text)' : 'var(--link-a-text)'
}

export function linkBg(id: LinkId): string {
  return id === 'b' ? 'var(--link-b-bg)' : id === 'c' ? 'var(--link-c-bg)' : 'var(--link-a-bg)'
}
