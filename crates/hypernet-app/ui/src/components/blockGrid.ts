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

function stateLabel(c: Chunk): string {
  if (c.status === 'pending') return '未开始'
  if (c.status === 'active') return '下载中'
  return '已完成'
}

function tipOf(c: Chunk): string {
  const state = stateLabel(c)
  const link = c.link && c.link !== 'other' ? linkLabel(c.link) : '未归属'
  return `Chunk #${c.n} · ${state} · ${link}`
}

export function createBlockGrid(): BlockGrid {
  const el = h('div', { class: 'blocks' })
  let cells: HTMLElement[] = []

  function update(chunks: Chunk[]): void {
    if (cells.length !== chunks.length) {
      el.replaceChildren()
      cells = chunks.map((c) =>
        h('div', {
          class: 'blk',
          tabindex: '0',
          role: 'img',
          'data-n': String(c.n),
        }),
      )
      el.append(...cells)
    }
    chunks.forEach((c, i) => {
      const cls = classOf(c)
      const cell = cells[i]
      if (cell.className !== cls) cell.className = cls
      const tip = tipOf(c)
      // 自定义浮层（CSS ::after 读取 data-tip）+ aria 摘要 + 原生 title 兜底。
      cell.dataset.tip = tip
      cell.title = tip
      cell.setAttribute('aria-label', `${tip}（第 ${i + 1} / ${chunks.length} 块）`)
    })
  }

  return { el, update }
}
