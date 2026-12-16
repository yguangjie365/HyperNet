/** 链路合并示意图：两条虚线汇入节点，箭头指向聚合速率。 */

import type { Link } from '../lib/types'
import { splitSpeed } from '../lib/format'

const NS = 'http://www.w3.org/2000/svg'

export interface MergeDiagram {
  el: SVGSVGElement
  update(links: Link[]): void
}

function colorOf(id: Link['id']): string {
  return id === 'b' ? 'var(--link-b)' : id === 'c' ? 'var(--link-c)' : 'var(--link-a)'
}
function textOf(id: Link['id']): string {
  return id === 'b' ? 'var(--link-b-text)' : id === 'c' ? 'var(--link-c-text)' : 'var(--link-a-text)'
}

function el<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs: Record<string, string | number>,
  text?: string,
): SVGElementTagNameMap[K] {
  const node = document.createElementNS(NS, tag)
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, String(v))
  if (text != null) node.textContent = text
  return node
}

export function createMergeDiagram(): MergeDiagram {
  const svg = el('svg', { viewBox: '0 0 300 116', width: 300, height: 116, style: 'overflow:visible' })

  function render(links: Link[]): void {
    while (svg.firstChild) svg.removeChild(svg.firstChild)

    // v4.82（R4-11）：旧实现只画前两条。三链路时按三行分布；超过三条
    // 画前三条并在图底注明「其余 N 条已聚合」，不再静默丢弃。
    const activeAll = links.filter((l) => l.enabled && l.up)
    const active = activeAll.slice(0, 3)

    if (active.length === 0) {
      svg.appendChild(
        el(
          'text',
          {
            x: 0,
            y: 60,
            'font-family': 'Roboto Mono, monospace',
            'font-size': 10,
            'letter-spacing': 1,
            fill: 'var(--text-tertiary)',
          },
          'NO ACTIVE LINK',
        ),
      )
      return
    }

    // 单链路居中、双链路上下、三链路三行
    const ys = active.length === 1 ? [58] : active.length === 2 ? [26, 90] : [14, 52, 90]
    const nodeY = 58
    const nodeX = 180

    active.forEach((l, i) => {
      const y = ys[i]
      const { v, u } = splitSpeed(l.speed)

      svg.appendChild(el('circle', { cx: 8, cy: y, r: 3.2, fill: colorOf(l.id) }))
      svg.appendChild(
        el(
          'text',
          {
            x: 19,
            y: y - 4,
            'font-family': 'Roboto Mono, monospace',
            'font-size': 8.5,
            'letter-spacing': 1.4,
            fill: 'var(--text-tertiary)',
          },
          l.name.length > 8 ? `${l.name.slice(0, 8)}…` : l.name,
        ),
      )
      svg.appendChild(
        el(
          'text',
          {
            x: 19,
            y: y + 10,
            'font-family': 'Roboto Mono, monospace',
            'font-size': 12,
            'font-weight': 600,
            fill: textOf(l.id),
          },
          v,
        ),
      )
      svg.appendChild(
        el(
          'text',
          {
            x: 19 + 8 + v.length * 7.2,
            y: y + 10,
            'font-family': 'Roboto Mono, monospace',
            'font-size': 8.5,
            fill: 'var(--text-tertiary)',
          },
          ` ${u}`,
        ),
      )

      const ctrlY = y + (nodeY - y) * 0.55
      const up = y < nodeY
      const flat = y === nodeY
      svg.appendChild(
        el('path', {
          d: `M96 ${y + (flat ? 0 : up ? 4 : -4)} C140 ${ctrlY} 150 ${nodeY} ${nodeX - 6} ${nodeY + (flat ? 0 : up ? -2 : 2)}`,
          fill: 'none',
          stroke: colorOf(l.id),
          'stroke-width': 1.6,
          'stroke-dasharray': '5 4',
          'stroke-linecap': 'round',
          opacity: 0.85,
        }),
      )
    })

    // 合并节点
    svg.appendChild(
      el('circle', { cx: nodeX, cy: nodeY, r: 5.2, fill: 'none', stroke: 'var(--text)', 'stroke-width': 1.4 }),
    )
    svg.appendChild(el('circle', { cx: nodeX, cy: nodeY, r: 2.4, fill: 'var(--text)' }))

    svg.appendChild(
      el(
        'text',
        {
          x: nodeX + 16,
          y: nodeY - 12,
          'font-family': 'Roboto Mono, monospace',
          'font-size': 8,
          'letter-spacing': 1.5,
          fill: 'var(--text-tertiary)',
        },
        'COMBINED',
      ),
    )
    svg.appendChild(
      el('path', {
        d: `M${nodeX + 16} ${nodeY} H${nodeX + 48}`,
        stroke: 'var(--text)',
        'stroke-width': 3.4,
        'stroke-linecap': 'round',
      }),
    )
    svg.appendChild(
      el('path', {
        d: `M${nodeX + 42} ${nodeY - 6.5} L${nodeX + 51} ${nodeY} L${nodeX + 42} ${nodeY + 6.5}`,
        fill: 'var(--text)',
      }),
    )

    if (activeAll.length > active.length) {
      svg.appendChild(
        el(
          'text',
          {
            x: 19,
            y: 112,
            'font-family': 'Roboto Mono, monospace',
            'font-size': 8,
            'letter-spacing': 0.6,
            fill: 'var(--text-tertiary)',
          },
          `+${activeAll.length - active.length} 条链路已聚合`,
        ),
      )
    }
  }

  return { el: svg, update: render }
}
