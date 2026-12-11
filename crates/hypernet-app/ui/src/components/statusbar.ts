/** 底部状态栏：Core 健康点 / 聚合速率 / 版本。
 *  v4.58 UX：入口状态与 Core 文字说明已收敛到顶栏胶囊和侧栏 Core 区块，
 *  底栏只保留核心摘要（健康点 + 总速率 + 版本号），消除三处重复。 */

import { h } from '../lib/dom'
import { app } from '../lib/app'
import type { Snapshot } from '../lib/types'
import { fmtSpeed } from '../lib/format'

export function createStatusbar(): HTMLElement {
  // 仅保留一个 Core 健康点，不重复文字；真实原因挂 title。
  const coreDot = h('i', { class: 'core-dot' })
  const coreIt = h('span', { class: 'it', title: 'Core 服务状态' }, coreDot, 'Core')

  const aggText = h('b', null, '0.0 MB/s')
  const version = h('span', { class: 'it' }, 'v0.1.0')

  const bar = h(
    'footer',
    { class: 'statusbar' },
    coreIt,
    h('span', { class: 'sp' }),
    h('span', { class: 'it' }, '聚合 ', aggText),
    version,
  )

  app.onSnapshot((s: Snapshot) => {
    coreDot.style.background = s.core.running ? 'var(--link-a)' : 'var(--danger)'
    const coreErr = !s.core.running && s.core.error ? s.core.error : ''
    coreIt.title = s.core.running
      ? 'Core 服务运行中'
      : coreErr
        ? `Core 连接异常：${coreErr}`
        : 'Core 未运行'

    aggText.textContent = fmtSpeed(s.totalSpeed)
    version.textContent = `v${s.core.version}`
  })

  return bar
}
