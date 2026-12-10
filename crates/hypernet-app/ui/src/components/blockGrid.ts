/** 分块进度网格：一个方块 = 一个 chunk，颜色 = 交付该 chunk 字节最多的链路。 */

import { h } from '../lib/dom'
import { linkLabel } from '../lib/link'
import type { Chunk } from '../lib/types'

export interface BlockGrid {
  el: HTMLElement
  update(chunks: Chunk[]): void
}

function classOf(c: Chunk): string {
  if (c.status === 'pending' || !c.link || c.link === 'other') return 'blk'
  if (c.status === 'active') return c.link === 'b' ? 'blk pb' : c.link === 'c' ? 'blk pc' : 'blk pa'
  return c.link === 'b' ? 'blk b' : c.link === 'c' ? 'blk c' : 'blk a'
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
        ? `Chunk #${c.n} · ${linkLabel(c.link)}`
        : `Chunk #${c.n} · 未开始`
    })
  }

  return { el, update }
}
