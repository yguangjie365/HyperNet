/** 分块进度网格：一个方块 = 一个 chunk，颜色 = 交付该 chunk 字节最多的链路。 */

import { h } from '../lib/dom'
import type { Chunk } from '../lib/types'

export interface BlockGrid {
  el: HTMLElement
  update(chunks: Chunk[]): void
}

function classOf(c: Chunk): string {
  if (c.status === 'pending') return 'blk'
  if (c.status === 'active') return c.link === 'b' ? 'blk pb' : c.link === 'a' ? 'blk pa' : 'blk'
  return c.link === 'b' ? 'blk b' : c.link === 'a' ? 'blk a' : 'blk'
}

export function createBlockGrid(): BlockGrid {
  const el = h('div', { class: 'blocks' })
  let cells: HTMLElement[] = []

  function update(chunks: Chunk[]): void {
    if (cells.length !== chunks.length) {
      el.replaceChildren()
      cells = chunks.map(() => h('div', { class: 'blk' }))
      el.append(...cells)
    }
    chunks.forEach((c, i) => {
      const cls = classOf(c)
      if (cells[i].className !== cls) cells[i].className = cls
      cells[i].title = c.link
        ? `Chunk #${c.n} · ${c.link === 'b' ? '链路 B' : '链路 A'}`
        : `Chunk #${c.n} · 未开始`
    })
  }

  return { el, update }
}
