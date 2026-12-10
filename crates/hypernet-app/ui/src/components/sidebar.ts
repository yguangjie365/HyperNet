/** 侧栏导航（5 项）。 */

import { h, icon } from '../lib/dom'
import { app, type ViewId } from '../lib/app'
import type { Snapshot } from '../lib/types'
import { fmtSpeed } from '../lib/format'

interface NavDef {
  id: ViewId
  label: string
  markup: string
}

const ITEMS: NavDef[] = [
  {
    id: 'p1',
    label: '总览',
    markup:
      '<rect x="3" y="3" width="7" height="7" rx="1.6"/><rect x="14" y="3" width="7" height="7" rx="1.6"/>' +
      '<rect x="3" y="14" width="7" height="7" rx="1.6"/><rect x="14" y="14" width="7" height="7" rx="1.6"/>',
  },
  {
    id: 'p2',
    label: '下载接管',
    markup: '<path d="M12 3v12"/><path d="M7 11l5 5 5-5"/><path d="M4 20h16"/>',
  },
  {
    id: 'p3',
    label: '应用加速',
    markup:
      '<line x1="6" y1="11" x2="10" y2="11"/><line x1="8" y1="9" x2="8" y2="13"/>' +
      '<line x1="15" y1="12" x2="15.01" y2="12"/><line x1="18" y1="10" x2="18.01" y2="10"/>' +
      '<path d="M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z"/>',
  },
  {
    id: 'p4',
    label: '链路详情',
    markup:
      '<path d="M9 17H7A5 5 0 0 1 7 7h2"/><path d="M15 7h2a5 5 0 1 1 0 10h-2"/><line x1="8" y1="12" x2="16" y2="12"/>',
  },
  {
    id: 'p5',
    label: '设置',
    markup:
      '<path d="M4 7h10M18 7h2M4 12h4M12 12h8M4 17h12M20 17h0"/>' +
      '<circle cx="16" cy="7" r="1.6"/><circle cx="10" cy="12" r="1.6"/><circle cx="18" cy="17" r="1.6"/>',
  },
]

export function createSidebar(): HTMLElement {
  const buttons = new Map<ViewId, HTMLElement>()

  const nav = h('nav', { class: 'nav' })
  for (const item of ITEMS) {
    const btn = h(
      'button',
      { class: 'nav-item', 'aria-label': item.label, onclick: () => app.setView(item.id) },
      icon(item.markup, 15, 1.5),
      h('span', null, item.label),
    )
    buttons.set(item.id, btn)
    nav.appendChild(btn)
  }

  const coreState = h('b', null, '● RUNNING')
  const entryState = h('span', null, '入口 —')
  const foot = h('div', { class: 'side-foot' }, 'CORE SERVICE', h('br'), coreState, h('br'), entryState)

  app.onView((v) => {
    for (const [id, btn] of buttons) btn.classList.toggle('on', id === v)
  })

  app.onSnapshot((s: Snapshot) => {
    coreState.textContent = s.core.running ? '● RUNNING' : '● STOPPED'
    coreState.style.color = s.core.running ? 'var(--link-a-text)' : 'var(--danger)'
    // 流量入口以 Core 真实探测为准，不再写死「E1 · 系统代理」。
    const t = s.core.tunnel
    // T-10：Core 连上 ≠ 数据面在跑；没有 TUN 也没有真实吞吐时如实显示未运行。
    entryState.textContent = t?.running
      ? '入口 TUN · 全局分流'
      : s.core.running && s.totalSpeed > 0
        ? s.core.entry
        : s.core.running
          ? '入口 未运行（数据面未启动）'
          : '入口 未连接'
  })

  return h('aside', { class: 'sidebar' }, nav, foot)
}

/** 供状态栏复用的速率文本。 */
export function speedLabel(s: Snapshot): string {
  return fmtSpeed(s.totalSpeed)
}
