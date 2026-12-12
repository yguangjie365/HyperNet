/** P1 总览：Hero（合并图 / 聚合速率 / 吞吐曲线）+ 链路状态 + 活跃任务 + 运行期统计。 */

import { h, icon, replace } from '../lib/dom'
import { fmtBytes, fmtSpeed, progressPct, splitDuration, splitSpeed } from '../lib/format'
import { linkColor } from '../lib/link'
import { app, type ViewId } from '../lib/app'
import type { Link, Snapshot, Task } from '../lib/types'
import { createMergeDiagram } from '../components/mergeDiagram'
import { createThroughputChart } from '../components/throughputChart'
import type { View } from './types'

/**
 * v4.58 UX：把总览的"监控项"变成可跳转到对应操作页的入口，打通闭环。
 * 用 role/tabindex + Enter/Space 保持键盘可达，title 说明去向。
 */
function asJump(el: HTMLElement, view: ViewId, tip: string, taskId?: string): HTMLElement {
  el.classList.add('jumpable')
  el.setAttribute('role', 'button')
  el.setAttribute('tabindex', '0')
  el.title = tip
  const jump = (): void => {
    if (taskId) app.setFocusTask(taskId)
    app.setView(view)
  }
  el.addEventListener('click', jump)
  el.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault()
      jump()
    }
  })
  return el
}

const IC_DOWNLOAD = '<path d="M12 4v10"/><path d="M8 11l4 4 4-4"/><path d="M5 19h14"/>'
const IC_APP =
  '<line x1="6" y1="11" x2="10" y2="11"/><line x1="8" y1="9" x2="8" y2="13"/>' +
  '<line x1="15" y1="12" x2="15.01" y2="12"/><line x1="18" y1="10" x2="18.01" y2="10"/>' +
  '<path d="M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z"/>'
const IC_PAUSE = '<rect x="6" y="5" width="3.4" height="14" rx="1"/><rect x="14.6" y="5" width="3.4" height="14" rx="1"/>'

function linkCard(l: Link): { el: HTMLElement; update(l: Link): void; id: string } {
  // 审查项 12：按链路 id 取色，支持第三条链路（c）在总览可见。
  const color = linkColor(l.id)
  const dot = h('i', { style: { background: color, width: '7px', height: '7px', borderRadius: '50%', display: 'block', flex: 'none' } })
  const name = h('div', { class: 'card-name' }, l.name)
  const state = h('span', { class: 'card-state' })
  const kind = h('div', { class: 'card-kind' }, l.kind)

  // v4.59：把原本挤在一行的网卡名/IP/IfIndex 拆成带标签的信息区，
  // 长网卡名与地址各自独立截断，鼠标悬浮可看全文。
  const ifaceVal = h('div', { class: 'info-v' })
  const ipVal = h('div', { class: 'info-v' })
  const indexVal = h('div', { class: 'info-v' })
  const infoRow = (key: string, value: HTMLElement): HTMLElement[] => [
    h('div', { class: 'info-k' }, key),
    value,
  ]
  const info = h('div', { class: 'card-info' }, ...infoRow('网卡', ifaceVal), ...infoRow('IPv4', ipVal), ...infoRow('接口', indexVal))

  const el = h(
    'div',
    { class: 'card' },
    h('div', { class: 'card-head' }, dot, name, state, kind),
    info,
    // v4.64：链路卡不再展示延迟——数据面不做主动探测，该字段恒为"—"，
    // 只是无效占位。速率（Hero 已展示）与延迟都已移除，卡片只保留真实信息。
  )

  function update(v: Link): void {
    const c = linkColor(v.id)
    dot.style.background = c
    // v4.58：保留 jumpable（asJump 绑定点击，update 重设 class 时不能抹掉）。
    el.className = `card jumpable ${v.id === 'other' ? '' : v.id}`
    name.textContent = v.name
    kind.textContent = v.kind
    const online = v.enabled && v.up
    state.textContent = online ? '在线' : v.up ? '已禁用' : '离线'
    state.className = `card-state ${online ? 'on' : 'off'}`

    ifaceVal.textContent = v.description || v.name || '—'
    ifaceVal.title = ifaceVal.textContent
    ipVal.textContent = v.ipv4 ?? '未获取地址'
    ipVal.title = ipVal.textContent
    indexVal.textContent = v.ifIndex > 0 ? `IfIndex ${v.ifIndex}` : '—'
    indexVal.title = v.guid ? `GUID ${v.guid}` : '无接口 GUID'

    el.style.opacity = online ? '1' : '0.62'
  }

  asJump(el, 'p4', '打开「链路详情」查看出口绑定与接口明细')
  update(l)
  return { el, update, id: l.id }
}

function taskRow(t: Task, share: number, tunnelRunning: boolean): HTMLElement {
  if (t.kind === 'download') {
    const ratio = progressPct(t.doneBytes, t.totalBytes, t.status === 'complete')
    const isDone = t.status === 'complete'
    // N-20：失败是终态，不能继续按"下载接管 + 速率"渲染。
    const isError = t.status === 'error'
    const statusTag = isError
      ? h('span', { class: 'tag err' }, '失败')
      : t.direct
        ? h('span', { class: 'tag warn' }, '直连未加速')
        : isDone
          ? h('span', { class: 'tag ok' }, '已完成')
          : t.status === 'paused'
            ? h('span', { class: 'tag' }, '已暂停')
            : h('span', { class: 'tag ok' }, '下载接管')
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
    return asJump(row, 'p2', '打开「下载接管」查看分块与链路贡献', t.id)
  }

  const row = h(
    'div',
    { class: 'task' },
    h('div', { class: 'ic' }, icon(IC_APP, 14, 1.5)),
    h(
      'div',
      null,
      h('div', { class: 'nm' }, h('span', { class: 'txt' }, `${t.name} · ${t.rules > 0 ? '加速中' : '直连'}`), h('span', { class: 'tag ok' }, '应用加速')),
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
  return asJump(row, 'p3', '打开「应用加速」查看该进程的策略与连接', t.id)
}

export function createOverview(): View {
  const merge = createMergeDiagram()
  const chart = createThroughputChart()

  const speedEl = h('div', { class: 'hero-speed' }, '0.0')
  const unitEl = h('div', { class: 'hero-unit' }, 'MB/s')
  const subEl = h('div', { class: 'hero-sub' })
  const badge = h('div', { class: 'gain-badge idle' }, '链路聚合待启用')

  const tasksWrap = h('div', { class: 'tasks' })
  const taskMeta = h('div', { class: 'meta' })
  // 手动清除已完成任务：不自动清除，保留聚合统计回看能力；
  // 仅在存在终态任务时显示，避免空列表时误触。
  const clearDoneBtn = h(
    'button',
    {
      class: 'btn sm sec',
      title: '清除所有已完成/失败/取消的接管任务（不影响进行中的任务）',
      onclick: () => {
        app.source.clearCompletedDownloads()
      },
    },
    '清除已完成',
  )
  clearDoneBtn.style.display = 'none'

  // 审查项 12：预建 3 张链路卡（a/b/c），update 时按真实链路数显示，
  // 第三条链路不再在总览不可见。
  const emptyLink = (id: 'a' | 'b' | 'c'): Link => ({ id, name: `链路 ${id.toUpperCase()}`, kind: 'NET', ifIndex: 0, guid: '', ipv4: null, mtu: 0, description: '', up: false, enabled: false, speed: 0, latencyMs: null, lossPct: 0, totalBytes: 0, weight: 1 })
  const cards = [linkCard(emptyLink('a')), linkCard(emptyLink('b')), linkCard(emptyLink('c'))]
  const cardsRow = h('div', { class: 'card-grid' }, ...cards.map((c) => c.el))
  const linkMeta = h('div', {
    class: 'meta',
    title: 'SWRR（Smooth Weighted Round-Robin）：Core 按各链路实时容量自动分配下载份额，无需手动设置权重。',
  })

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
    // HN-07：统计口径是「Core 本次启动以来」，不是自然日；标签必须如实，
    // 否则跨午夜运行会把昨天的累计显示成今日数据。
    h(
      'div',
      {
        class: 's',
        title: '口径为 Core 本次启动以来的经代理流量 + 接管下载字节，非自然日累计；重启 Core 后从零开始',
      },
      h('div', { class: 'k' }, '本次运行加速'),
      statVals.today,
    ),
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
        h('div', { class: 'lbl-cn', style: { marginBottom: '9px' } }, '聚合速率'),
        h('div', { class: 'hero-speed-wrap' }, speedEl, unitEl),
        subEl,
        badge,
      ),
      h('div', null, h('div', { class: 'lbl-cn', style: { marginBottom: '6px' } }, '吞吐 · 最近 60 秒'), chart.el),
    ),
    // 审查项 12：运行期统计上移为首屏固定条，1180×760 下不再被滚动区裁掉。
    stats,
    h(
      'div',
      { class: 'view-scroll' },
      h(
        'div',
        { class: 'content' },
        h(
          'div',
          null,
          h('div', { class: 'sec-head' }, h('div', { class: 'lbl-cn' }, '链路状态'), linkMeta),
          cardsRow,
        ),
        h(
          'div',
          null,
          h(
            'div',
            { class: 'sec-head' },
            h('div', { class: 'lbl-cn' }, '活跃任务'),
            clearDoneBtn,
            taskMeta,
          ),
          tasksWrap,
        ),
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

    // v4.59：原增益徽章按瞬时速率显隐，链路冷却时会反复跳变造成闪烁。
    // 改为常驻、只表达聚合状态；数值增益保留在 title 中供需要时查看。
    const best = active.reduce((m, l) => Math.max(m, l.speed), 0)
    const gain = best > 0 ? s.totalSpeed / best : 0
    const on = active.length >= 2
    badge.className = `gain-badge ${on ? 'on' : 'idle'}`
    badge.textContent = on ? 'SWRR 自适应聚合' : '链路聚合待启用'
    badge.title = on
      ? `${active.length} 条链路参与聚合 · 当前增益 ${gain.toFixed(1)}× 单链路最优`
      : '启用至少两条可用链路后自动进入 SWRR 聚合'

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
    // 审查项 13：无活跃任务时给出说明性空态，避免只剩一个空边框。
    if (visible.length === 0) {
      replace(
        tasksWrap,
        h('div', { class: 'task-empty' }, '暂无活跃任务 · 浏览器下载或应用加速启动后显示于此'),
      )
    } else {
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
    }
    const dl = visible.filter((t) => t.kind === 'download').length
    const app = visible.filter((t) => t.kind === 'app').length
    taskMeta.textContent = `${visible.length} 项 · ${dl} 下载 / ${app} 应用`
    const hasTerminal = s.tasks.some(
      (t) => t.kind === 'download' && ['complete', 'error', 'canceled'].includes(t.status),
    )
    clearDoneBtn.style.display = hasTerminal ? '' : 'none'

    // 链路卡：按真实链路数显示（审查项 12，第三条链路可见）
    s.links.slice(0, 3).forEach((l, i) => {
      cards[i].update(l)
      cards[i].el.style.display = ''
    })
    for (let i = s.links.length; i < cards.length; i++) cards[i].el.style.display = 'none'
    const shown = Math.min(s.links.length, 3)
    cardsRow.style.gridTemplateColumns = shown >= 3 ? 'repeat(3, 1fr)' : shown === 2 ? '1fr 1fr' : '1fr'

    // v4.56 R-05：Core 使用容量探测的自动 SWRR 权重，本地保存的 l.weight 未下发，
    // 不能再把它当生效值展示，与设置页「自动」口径保持一致。
    linkMeta.textContent = `${active.length} 已启用 · 自动权重（SWRR）`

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
