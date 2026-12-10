/**
 * 自绘标题栏（Windows 化：窗口按钮在右，44px 高）。
 *
 * decorations = false，所以拖动需要 data-tauri-drag-region；
 * 图标按钮上不能加该属性，否则点不动。
 */

import { h, icon } from '../lib/dom'
import { app } from '../lib/app'
import type { Snapshot } from '../lib/types'

const ICON_MOON = '<path d="M13.5 9.85A5.6 5.6 0 0 1 6.15 2.5a5.6 5.6 0 1 0 7.35 7.35Z"/>'
const ICON_SUN =
  '<circle cx="8" cy="8" r="3.2"/><path d="M8 1.5v1.6M8 12.9v1.6M14.5 8h-1.6M3.1 8H1.5M12.4 3.6l-1.13 1.13M4.73 11.27L3.6 12.4M12.4 12.4l-1.13-1.13M4.73 4.73L3.6 3.6"/>'

function isTauri(): boolean {
  return '__TAURI_INTERNALS__' in window
}

async function windowAction(action: 'minimize' | 'toggle-maximize' | 'close'): Promise<void> {
  if (!isTauri()) return
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    const w = getCurrentWindow()
    if (action === 'minimize') await w.minimize()
    else if (action === 'toggle-maximize') await w.toggleMaximize()
    else await w.close()
  } catch {
    /* 浏览器预览模式下静默忽略 */
  }
}

export function createTitlebar(): HTMLElement {
  const pillDot = h('i', { class: 'dot glow' })
  const pillText = h('span', null, '2 条链路已聚合')
  const pill = h('span', { class: 'pill' }, pillDot, pillText)

  const moon = icon(ICON_MOON, 15, 1.3, '0 0 16 16')
  moon.classList.add('ic-moon')
  const sun = icon(ICON_SUN, 15, 1.3, '0 0 16 16')
  sun.classList.add('ic-sun')

  const themeBtn = h(
    'button',
    { class: 'theme-btn', 'aria-label': '切换深色/浅色主题', onclick: () => app.toggleTheme() },
    moon,
    sun,
  )

  const bar = h(
    'header',
    { class: 'titlebar', 'data-tauri-drag-region': '' },
    h(
      'div',
      { class: 'brand', 'data-tauri-drag-region': '' },
      h('div', { class: 'brand-mark' }),
      h('div', { class: 'brand-name' }, 'HyPerNet'),
    ),
    h(
      'div',
      { class: 'right' },
      pill,
      themeBtn,
      h(
        'button',
        { class: 'wbtn', 'aria-label': '最小化', onclick: () => windowAction('minimize') },
        icon('<path d="M2 6h8"/>', 11, 1.2, '0 0 12 12'),
      ),
      h(
        'button',
        { class: 'wbtn', 'aria-label': '最大化', onclick: () => windowAction('toggle-maximize') },
        icon('<rect x="2.5" y="2.5" width="7" height="7" rx=".6"/>', 11, 1.2, '0 0 12 12'),
      ),
      h(
        'button',
        {
          class: 'wbtn close',
          'aria-label': '关闭',
          onclick: () => windowAction('close'),
        },
        icon('<path d="M2.6 2.6l6.8 6.8M9.4 2.6l-6.8 6.8"/>', 11, 1.2, '0 0 12 12'),
      ),
    ),
  )

  app.onSnapshot((s: Snapshot) => {
    const active = s.links.filter((l) => l.enabled && l.up)
    const n = active.length
    // T-10：物理网卡 Up 不等于数据面已聚合。Core 未连或没有真实流量时，
    // 不再显示「2 条链路已聚合」制造已生效的错觉。
    const dataPlane = s.core.running && (s.core.tunnel?.running === true || s.totalSpeed > 0)
    if (!dataPlane) {
      pill.className = 'pill neutral'
      pillDot.className = 'dot'
      pillDot.style.background = 'var(--neutral)'
      pillText.textContent = '未连接 · 数据面未运行'
    } else if (n >= 2) {
      pill.className = 'pill'
      pillDot.style.background = ''
      pillDot.className = 'dot glow'
      pillText.textContent = `${n} 条链路已聚合`
    } else if (n === 1) {
      pill.className = 'pill neutral'
      pillDot.className = 'dot'
      pillDot.style.background = 'var(--neutral)'
      pillText.textContent = '单链路模式'
    } else {
      pill.className = 'pill neutral'
      pillDot.className = 'dot'
      pillDot.style.background = 'var(--neutral)'
      pillText.textContent = '未启用链路'
    }
  })

  return bar
}
