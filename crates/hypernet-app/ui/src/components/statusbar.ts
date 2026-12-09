/** 底部状态栏：服务 / 入口 / 聚合速率 / 版本。 */

import { h } from '../lib/dom'
import { app } from '../lib/app'
import type { Snapshot } from '../lib/types'
import { fmtSpeed } from '../lib/format'

export function createStatusbar(): HTMLElement {
  const coreDot = h('i')
  const coreText = h('b', null, '运行中')

  const entryDot = h('i')
  const entryText = h('b', null, '—')

  const aggText = h('b', null, '0.0 MB/s')
  const version = h('span', { class: 'it' }, 'v0.1.0')

  const bar = h(
    'footer',
    { class: 'statusbar' },
    h('span', { class: 'it' }, coreDot, 'Core 服务 ', coreText),
    h('span', { class: 'it' }, entryDot, '入口 ', entryText),
    h('span', { class: 'sp' }),
    h('span', { class: 'it' }, '聚合 ', aggText),
    version,
  )

  app.onSnapshot((s: Snapshot) => {
    coreDot.style.background = s.core.running ? 'var(--link-a)' : 'var(--danger)'
    coreText.textContent = s.core.running ? '运行中' : '未运行'

    entryDot.style.background = s.core.running ? 'var(--link-a)' : 'var(--accent)'
    entryText.textContent = s.core.entry

    aggText.textContent = fmtSpeed(s.totalSpeed)
    version.textContent = `v${s.core.version}`
  })

  return bar
}
