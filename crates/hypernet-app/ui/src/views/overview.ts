/** P1 总览：Hero（合并图 / 聚合速率 / 吞吐曲线）+ 活跃任务 + 链路状态 + 今日统计。 */

import { h, icon, replace } from '../lib/dom'
import { fmtBytes, fmtSpeed, pct, splitDuration, splitSpeed } from '../lib/format'
import type { Link, Snapshot, Task } from '../lib/types'
import { createMergeDiagram } from '../components/mergeDiagram'
import { createThroughputChart } from '../components/throughputChart'
import type { View } from './types'

const IC_DOWNLOAD = '<path d="M12 4v10"/><path d="M8 11l4 4 4-4"/><path d="M5 19h14"/>'
const IC_APP =
  '<line x1="6" y1="11" x2="10" y2="11"/><line x1="8" y1="9" x2="8" y2="13"/>' +
  '<line x1="15" y1="12" x2="15.01" y2="12"/><line x1="18" y1="10" x2="18.01" y2="10"/>' +
  '<path d="M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z"/>'
const IC_PAUSE = '<rect x="6" y="5" width="3.4" height="14" rx="1"/><rect x="14.6" y="5" width="3.4" height="14" rx="1"/>'

function linkCard(l: Link): { el: HTMLElement; update(l: Link): void } {
  const isA = l.id === 'a'
  const dot = h('i', { style: { background: isA ? 'var(--link-a)' : 'var(--link-b)', width: '7px', height: '7px', borderRadius: '50%', display: 'block', flex: 'none' } })
  const name = h('div', { class: 'card-name' }, l.name)
  const kind = h('div', { class: 'card-kind' }, l.kind)
  const idLine = h('div', { class: 'card-id' })
  const speedVal = h('div', { class: 'card-n' })
  const latVal = h('div', { class: 'card-n', style: { fontSize: '14px' } })

  const el = h(
    'div',
    { class: `card ${isA ? 'a' : 'b'}` },
    h('div', { class: 'card-head' }, dot, name, kind),
    idLine,
    h(
      'div',
      { class: 'card-row' },
      h('div', null, h('div', { class: 'card-k' }, '当前速率'), speedVal),
      h('div', { style: { textAlign: 'right' } }, h('div', { class: 'card-k' }, '延迟'), latVal),
    ),
    h('div', { class: `card-stat`, style: { background: isA ? 'var(--link-a)' : 'var(--link-b)' } }),
  )

  function update(v: Link): void {
    name.textContent = v.name
    kind.textContent = v.kind
    idLine.textContent = `${v.description || '—'} · ${v.ipv4 ?? '无地址'} · IfIndex ${v.ifIndex}`
    const { v: sv, u: su } = splitSpeed(v.speed)
    replace(speedVal, sv, h('small', null, su))
    replace(latVal, v.latencyMs == null ? '—' : String(v.latencyMs), h('small', null, v.latencyMs == null ? '' : 'ms'))
    el.style.opacity = v.enabled && v.up ? '1' : '0.55'
  }

  update(l)
  return { el, update }
}

function taskRow(t: Task, share: number, tunnelRunning: boolean): HTMLElement {
  if (t.kind === 'download') {
    const ratio = pct(t.doneBytes, t.totalBytes)
    const isDone = t.status === 'complete'
    // N-20：失败是终态，不能继续按"下载接管 + 速率"渲染。
    const isError = t.status === 'error'
    const statusTag = isError
      ? h('span', { class: 'tag' }, '失败')
      : isDone
        ? h('span', { class: 'tag' }, '已完成')
        : t.status === 'paused'
          ? h('span', { class: 'tag' }, '已暂停')
          : h('span', { class: 'tag a' }, '下载接管')
    const row = h(
      'div',
      { class: `task${t.status === 'paused' || isDone || isError ? ' dim' : ''}` },
      h('div', { class: 'ic' }, t.status === 'paused' ? icon(IC_PAUSE, 14, 1.5) : icon(IC_DOWNLOAD, 14, 1.5)),
      h(
        'div',
        null,
        h('div', { class: 'nm' }, h('span', { class: 'txt' }, t.name), statusTag),
        h(
          'div',
          { class: 'sub' },
          `${fmtBytes(t.doneBytes)} / ${fmtBytes(t.totalBytes)} · ${ratio}%` +
            (isError
              ? ` · 失败${t.error ? `：${t.error}` : ''}`
              : isDone
                ? ' · 已完成'
                : t.status === 'paused'
                  ? ' · 已暂停'
                  : ''),
        ),
      ),
      h('div', { class: 'val', style: { textAlign: 'left', fontFamily: 'var(--font-mono)' } }, `${ratio}%`),
      h('div', null, h('div', { class: 'bar' }, h('i', { style: { width: `${ratio}%` } }))),
      h('div', { class: 'val' }, isDone || isError || t.status === 'paused' ? '—' : fmtSpeed(t.speed)),
    )
    return row
  }

  const row = h(
    'div',
    { class: 'task' },
    h('div', { class: 'ic' }, icon(IC_APP, 14, 1.5)),
    h(
      'div',
      null,
      h('div', { class: 'nm' }, h('span', { class: 'txt' }, `${t.name} · ${t.rules > 0 ? '加速中' : '直连'}`), h('span', { class: 'tag b' }, '应用加速')),
      h('div', { class: 'sub' }, `${t.connections} 条连接 · ${t.exe} · ${t.rules > 0 ? '出口轮询' : '未走代理/未命中规则'}`),
    ),
    h('div', { class: 'val', style: { textAlign: 'left' } }, `${t.connections} 流`),
    h('div', null, h('div', { class: 'bar b' }, h('i', { style: { width: `${Math.round(share * 100)}%` } }))),
    h(
      'div',
      { class: 'val' },
      // TUN 下逐进程速率记在 tun2socks 名下，应用自身为 0；
      // 已判定加速中却显示 0 MB/s 会自相矛盾，宁可显示 "—"。
      t.rules > 0 && t.speed <= 0 && tunnelRunning ? '—' : fmtSpeed(t.speed),
    ),
  )
  return row
}

export function createOverview(): View {
  const merge = createMergeDiagram()
  const chart = createThroughputChart()

  const speedEl = h('div', { class: 'hero-speed' }, '0.0')
  const unitEl = h('div', { class: 'hero-unit' }, 'MB/s')
  const subEl = h('div', { class: 'hero-sub' })
  const badge = h('div', { class: 'gain-badge' })

  const tasksWrap = h('div', { class: 'tasks' })
  const taskMeta = h('div', { class: 'meta' })

  const cardA = linkCard({ id: 'a', name: '链路 A', kind: 'NET', ifIndex: 0, ipv4: null, mtu: 0, description: '', up: false, enabled: false, speed: 0, latencyMs: null, lossPct: 0, totalBytes: 0, weight: 1 })
  const cardB = linkCard({ id: 'b', name: '链路 B', kind: 'NET', ifIndex: 0, ipv4: null, mtu: 0, description: '', up: false, enabled: false, speed: 0, latencyMs: null, lossPct: 0, totalBytes: 0, weight: 1 })
  const cardsRow = h('div', { class: 'card-grid' }, cardA.el, cardB.el)
  const linkMeta = h('div', { class: 'meta' })

  const statVals = {
    today: h('div', { class: 'v' }),
    avg: h('div', { class: 'v' }),
    peak: h('div', { class: 'v' }),
    saved: h('div', { class: 'v' }),
    done: h('div', { class: 'v' }),
  }
  const stats = h(
    'div',
    { class: 'stats' },
    h('div', { class: 's' }, h('div', { class: 'k' }, '今日加速'), statVals.today),
    h('div', { class: 's' }, h('div', { class: 'k' }, '平均速率'), statVals.avg),
    h('div', { class: 's' }, h('div', { class: 'k' }, '峰值速率'), statVals.peak),
    h('div', { class: 's' }, h('div', { class: 'k' }, '加速时长'), statVals.saved),
    h('div', { class: 's' }, h('div', { class: 'k' }, '已完成任务'), statVals.done),
  )

  const el = h(
    'section',
    { class: 'view', id: 'p1' },
    h(
      'div',
      { class: 'hero' },
      merge.el,
      h(
        'div',
        null,
        h('div', { class: 'lbl', style: { marginBottom: '9px' } }, '聚合速率'),
        h('div', { class: 'hero-speed-wrap' }, speedEl, unitEl),
        subEl,
        badge,
      ),
      h('div', null, h('div', { class: 'lbl', style: { marginBottom: '6px' } }, '吞吐 · 最近 60 秒'), chart.el),
    ),
    h(
      'div',
      { class: 'view-scroll' },
      h(
        'div',
        { class: 'content' },
        h(
          'div',
          null,
          h('div', { class: 'sec-head' }, h('div', { class: 'lbl' }, '活跃任务'), taskMeta),
          tasksWrap,
        ),
        h(
          'div',
          null,
          h('div', { class: 'sec-head' }, h('div', { class: 'lbl' }, '链路状态'), linkMeta),
          cardsRow,
        ),
        stats,
      ),
    ),
  )

  function update(s: Snapshot): void {
    merge.update(s.links)
    chart.update(s.history)

    const { v, u } = splitSpeed(s.totalSpeed)
    speedEl.textContent = v
    unitEl.textContent = u

    const active = s.links.filter((l) => l.enabled && l.up)
    subEl.replaceChildren(
      '平均 ',
      h('b', null, fmtSpeed(s.avgSpeed)),
      ' · 峰值 ',
      h('b', null, fmtSpeed(s.peakSpeed)),
    )

    const best = active.reduce((m, l) => Math.max(m, l.speed), 0)
    const gain = best > 0 ? s.totalSpeed / best : 0
    badge.textContent = gain > 1.05 ? `${gain.toFixed(1)}× 单链路最优` : '单链路运行中'

    // 任务
    // 应用卡只在真正运行时进入"活跃任务"列表，否则总览会被未启动的
    // Steam/WeGame 占位行填满（它们的真实数据在"应用加速"页）。
    // T-09：`running` 只表示进程有 TCP 连接；只有 `rules>0`（app.stats.proxied）
    // 才是真被加速。直连进程不进入活跃任务列表，避免与应用页状态矛盾。
    const visible = s.tasks.filter((t) => t.kind !== 'app' || (t.running && t.rules > 0))
    const appConns = visible.reduce(
      (n, t) => n + (t.kind === 'app' ? t.connections : 0),
      0,
    )
    const tunnelRunning = s.core.tunnel?.running === true
    replace(
      tasksWrap,
      ...visible.map((t) =>
        taskRow(
          t,
          t.kind === 'app' && appConns > 0 ? t.connections / appConns : 0,
          tunnelRunning,
        ),
      ),
    )
    const dl = visible.filter((t) => t.kind === 'download').length
    const app = visible.filter((t) => t.kind === 'app').length
    taskMeta.textContent = `${visible.length} 项 · ${dl} 下载 / ${app} 应用`

    // 链路卡
    const [l0, l1] = s.links
    if (l0) {
      cardA.update(l0)
      cardA.el.style.display = ''
    } else cardA.el.style.display = 'none'
    if (l1) {
      cardB.update(l1)
      cardB.el.style.display = ''
    } else cardB.el.style.display = 'none'
    cardsRow.style.gridTemplateColumns = s.links.length >= 2 ? '1fr 1fr' : '1fr'

    linkMeta.textContent = `${active.length} 已启用 · 权重 ${active.map((l) => `${l.weight}×`).join(' : ') || '—'}`

    // 统计
    const today = fmtBytes(s.todayBytes)
    const [todayV, todayU] = today.split(' ')
    replace(statVals.today, todayV, h('small', null, todayU))
    const avg = fmtSpeed(s.avgSpeed).split(' ')
    replace(statVals.avg, avg[0], h('small', null, avg[1]))
    const peak = fmtSpeed(s.peakSpeed).split(' ')
    replace(statVals.peak, peak[0], h('small', null, peak[1]))
    // 「加速时长」用真实有加速流量的累计秒数（accelSeconds），
    // 不再显示无法核实的「节省时间」估算值。
    const [d1, d2] = splitDuration(s.accelSeconds)
    replace(statVals.saved, d1[0], h('small', null, d1[1]), ' ', d2[0], h('small', null, d2[1]))
    statVals.done.textContent = String(s.completedTasks)
  }

  return { el, update }
}
