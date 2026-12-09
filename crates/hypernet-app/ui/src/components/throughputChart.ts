/**
 * 吞吐曲线：堆叠面积（底层链路 A、上层为增量）+ 顶部总速率描边。
 *
 * 只更新 path 的 d 属性，不重建 DOM —— 每秒一次重绘保持平滑。
 */

const NS = 'http://www.w3.org/2000/svg'
const W = 320
const H = 118
const TOP = 8
const BASE = 112

export interface ThroughputChart {
  el: SVGSVGElement
  update(series: { a: number[]; total: number[] }): void
}

function node<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs: Record<string, string | number>,
): SVGElementTagNameMap[K] {
  const n = document.createElementNS(NS, tag)
  for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, String(v))
  return n
}

/** 曲线到面积：从基线起闭合。 */
function areaPath(vals: number[], max: number, fromBase = BASE, toTop = TOP): string {
  if (vals.length < 2) return ''
  const n = vals.length
  const pts = vals.map((v, i) => {
    const x = (i / (n - 1)) * W
    const y = fromBase - (Math.min(v, max) / max) * (fromBase - toTop)
    return `${x.toFixed(1)} ${y.toFixed(1)}`
  })
  return `M0 ${fromBase} L${pts.join(' L')} L${W} ${fromBase} Z`
}

/** 堆叠带：底边沿 lower 曲线，顶边沿 upper 曲线。 */
function bandPath(lower: number[], upper: number[], max: number): string {
  if (lower.length < 2 || upper.length < 2) return ''
  const n = upper.length
  const top = upper.map((v, i) => {
    const x = (i / (n - 1)) * W
    const y = BASE - (Math.min(v, max) / max) * (BASE - TOP)
    return `${x.toFixed(1)} ${y.toFixed(1)}`
  })
  const bottom = lower
    .map((v, i) => {
      const x = (i / (n - 1)) * W
      const y = BASE - (Math.min(v, max) / max) * (BASE - TOP)
      return `${x.toFixed(1)} ${y.toFixed(1)}`
    })
    .reverse()
  return `M${top.join(' L')} L${bottom.join(' L')} Z`
}

function linePath(vals: number[], max: number): string {
  if (vals.length < 2) return ''
  const n = vals.length
  return vals
    .map((v, i) => {
      const x = (i / (n - 1)) * W
      const y = BASE - (Math.min(v, max) / max) * (BASE - TOP)
      return `${i === 0 ? 'M' : 'L'}${x.toFixed(1)} ${y.toFixed(1)}`
    })
    .join(' ')
}

function smooth(vals: number[]): number[] {
  if (vals.length < 3) return vals
  const out: number[] = []
  for (let i = 0; i < vals.length; i++) {
    const a = vals[Math.max(0, i - 1)]
    const b = vals[i]
    const c = vals[Math.min(vals.length - 1, i + 1)]
    out.push((a + b * 2 + c) / 4)
  }
  return out
}

export function createThroughputChart(): ThroughputChart {
  const svg = node('svg', {
    viewBox: `0 0 ${W} ${H}`,
    width: '100%',
    height: H,
    preserveAspectRatio: 'none',
    style: 'overflow:visible;color:var(--text-tertiary)',
  })

  const defs = node('defs', {})
  defs.innerHTML = `
    <linearGradient id="tp-a" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="var(--link-a)" stop-opacity=".62"/>
      <stop offset="100%" stop-color="var(--link-a)" stop-opacity=".12"/>
    </linearGradient>
    <linearGradient id="tp-b" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="var(--link-b)" stop-opacity=".52"/>
      <stop offset="100%" stop-color="var(--link-b)" stop-opacity=".08"/>
    </linearGradient>`

  const grids = [30, 66, 102].map((y) =>
    node('line', {
      x1: 0,
      y1: y,
      x2: W,
      y2: y,
      stroke: 'currentColor',
      'stroke-opacity': 0.16,
      'stroke-width': 1,
    }),
  )

  const areaA = node('path', { d: '', fill: 'url(#tp-a)' })
  const areaB = node('path', { d: '', fill: 'url(#tp-b)' })
  const line = node('path', { d: '', fill: 'none', stroke: 'var(--node-accent)', 'stroke-width': 1.6 })
  const head = node('circle', { cx: W, cy: BASE, r: 2.6, fill: 'var(--node-accent)' })

  svg.append(defs, ...grids, areaA, areaB, line, head)

  function update(series: { a: number[]; total: number[] }): void {
    const a = smooth(series.a)
    const total = smooth(series.total)
    if (total.length < 2) return

    const peak = Math.max(...total, 1)
    const max = peak * 1.15

    areaA.setAttribute('d', areaPath(a, max))
    areaB.setAttribute('d', bandPath(a, total, max))
    line.setAttribute('d', linePath(total, max))

    const last = total[total.length - 1]
    const y = BASE - (Math.min(last, max) / max) * (BASE - TOP)
    head.setAttribute('cy', y.toFixed(1))
  }

  return { el: svg, update }
}
