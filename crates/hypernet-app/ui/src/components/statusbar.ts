/** 底部状态栏：服务 / 入口 / 聚合速率 / 版本。 */

import { h } from '../lib/dom'
import { app } from '../lib/app'
import { getEntryState } from '../lib/entry'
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
    h('span', { class: 'it' }, entryDot, entryText),
    h('span', { class: 'sp' }),
    h('span', { class: 'it' }, '聚合 ', aggText),
    version,
  )

  app.onSnapshot((s: Snapshot) => {
    coreDot.style.background = s.core.running ? 'var(--link-a)' : 'var(--danger)'
    // 建议 7：连不上时展示后端给出的真实原因（含 DACL 收紧时的 --install 引导），
    // 不再只写笼统的「未运行」。title 承载完整文案，避免撑破状态栏布局。
    const coreErr = !s.core.running && s.core.error ? s.core.error : ''
    coreText.textContent = s.core.running ? '运行中' : coreErr ? '连接异常' : '未运行'
    coreText.title = coreErr

    // 审查项 8：入口显示统一真源，TUN 运行时不再显示「系统代理」，
    // 系统代理启用但空闲时也不再显示未连接。
    const entry = getEntryState(s)
    entryDot.style.background = entry.active ? 'var(--link-a)' : 'var(--accent)'
    entryText.textContent = entry.detail

    aggText.textContent = fmtSpeed(s.totalSpeed)
    version.textContent = `v${s.core.version}`
  })

  return bar
}
