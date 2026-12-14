/** P2 下载接管：文件头 + 分块网格 + 链路贡献 + 链路表格 + 连接明细。 */

import { h, icon, replace } from '../lib/dom'
import { app } from '../lib/app'
import { fmtBytes, fmtRemain, fmtSpeed, pct, progressPct, splitSpeed } from '../lib/format'
import { linkColor, linkLabel, linkText } from '../lib/link'
import type { DownloadTask, LinkId, Snapshot } from '../lib/types'
import { createBlockGrid } from '../components/blockGrid'
import type { View } from './types'

const IC_EMPTY_DOWNLOAD =
  '<path d="M12 3v12"/><path d="M7 11l5 5 5-5"/><path d="M4 20h16"/>'

/** 终态：总览不展示，历史回看只在下载页任务条里。 */
const TERMINAL_STATUS = new Set(['complete', 'error', 'canceled'])

/** 任务条状态文案（与详情页头部口径一致，避免两处措辞不同）。 */
const STATUS_LABEL: Record<string, string> = {
  active: '进行中',
  paused: '已暂停',
  complete: '已完成',
  error: '失败',
  canceled: '已取消',
}

function emptyState(): HTMLElement {
  // 审查项 13：空态 = 图标 + 说明 + 主操作。阈值由扩展配置，UI 不再写死
  // 「≥100 MB」这类会与设置页可配置值矛盾的数字，改为「达到当前阈值时」。
  const goSettings = h('button', { class: 'btn sm sec', onclick: () => app.setView('p5') }, '查看入口设置')
  return h(
    'div',
    { class: 'empty' },
    icon(IC_EMPTY_DOWNLOAD, 44, 1.2),
    h('div', { class: 't' }, '当前没有进行中的下载接管任务'),
    h('div', { class: 'meta' }, '当浏览器下载达到扩展配置的阈值时，HyperNet 会自动接管并多链路分块'),
    h('div', { class: 'act' }, goSettings),
  )
}

export function createDownloads(): View {
  const grid = createBlockGrid()

  const ext = h('div', { class: 'ext' }, 'FILE')
  const name = h('div', { class: 'nm' }, '—')
  const meta = h('div', { class: 'meta' }, '')
  const bigSpeed = h('div', { class: 'big' })
  // 峰值/平均作为速率区副行：完成后「当前速率」恒为 0，这两项才是
  // 用户判断加速效果的依据。放副行也不会把文件名的元信息挤成两行。
  const rateExtra = h('div', {
    class: 'rate-extra',
    title: '峰值按 1 秒窗口统计；平均为「已下载字节 / 任务耗时」',
  })

  const legend = h('div', { class: 'legend' })
  const chunkMeta = h('div', { class: 'meta' })

  const contribBar = h('div', { class: 'cbar' })
  const contribRows = h('div', { style: { display: 'flex', flexDirection: 'column', gap: '7px' } })

  const tblBody = h('div')
  const streamBody = h('div', { class: 'streams' })
  const directNotice = h(
    'div',
    { class: 'notice-warn' },
    '当前下载走系统直连：数据面未启动，没有链路贡献证据。请在「设置 → 流量入口」启用 TUN 或系统代理，或重新打开链路开关让出口池就绪。',
  )
  directNotice.style.display = 'none'
  // v4.52：数据面在运行但所有出口都冷却时，Core 会拒绝接管并把下载交回
  // 浏览器原生通道（文件不丢）。这里给出常驻提示，避免用户以为"程序没反应"。
  const egressNotice = h('div', { class: 'notice-err', role: 'alert' })
  egressNotice.style.display = 'none'
  // v4.56 R-04：Core 的任务列表按 64 KiB 帧预算裁剪/摘要化后必须显式提示，
  // 否则用户会以为只下载过当前显示的几个文件。
  const truncatedNotice = h(
    'div',
    { class: 'notice-warn', role: 'status' },
    '任务列表超过单次传输上限，仅显示最近任务（超长诊断信息已省略）。',
  )
  truncatedNotice.style.display = 'none'

  const footHint = h('div', { class: 'hint' })
  const pauseBtn = h(
    'button',
    { class: 'btn sec', onclick: () => current && app.source.pauseDownload(current.id) },
    '暂停',
  )
  const cancelBtn = h(
    'button',
    { class: 'btn dgr', onclick: () => current && app.source.cancelDownload(current.id) },
    '取消',
  )
  // 审查项 14：完成态提供最常用的「打开文件夹」主操作（设置页已有同款能力）。
  const openFolderBtn = h(
    'button',
    {
      class: 'btn pri',
      onclick: () => void (async () => {
        if (!current?.savePath) return
        try {
          const { invoke } = await import('@tauri-apps/api/core')
          await invoke('reveal_path', { path: current.savePath })
        } catch {
          /* 浏览器预览模式无 Tauri，忽略 */
        }
      })(),
    },
    '打开文件夹',
  )
  openFolderBtn.style.display = 'none'
  const footbar = h(
    'div',
    { class: 'footbar' },
    footHint,
    h('div', { class: 'sp' }),
    openFolderBtn,
    pauseBtn,
    cancelBtn,
  )

  let current: DownloadTask | null = null

  /**
   * v4.81：下载接管改为「任务列表 → 详情」两级。
   *
   * 打开页面先给任务卡片列表（进行中 + 已完成），点卡片才进详情；列表页可
   * 批量清除已完成，也可对单条终态任务指定清除。这样历史任务不再只能看
   * 「最近一条」，也不会一进页面就把详情顶在最上面。
   */
  const listMeta = h('div', { class: 'meta' })
  const clearAllBtn = h(
    'button',
    {
      class: 'btn sm sec',
      title: '清除所有已完成/失败/取消的接管任务（不删除已下载的文件）',
      onclick: () => app.source.clearCompletedDownloads(),
    },
    '清除已完成',
  )
  clearAllBtn.style.display = 'none'
  const taskCards = h('div', { class: 'task-cards' })
  const listView = h(
    'div',
    { class: 'view-scroll task-list-view' },
    h(
      'div',
      { class: 'sec-head task-list-head' },
      h('div', { class: 'ttl' }, h('div', { class: 'lbl-cn' }, '接管任务'), listMeta),
      clearAllBtn,
    ),
    taskCards,
  )
  const backBtn = h(
    'button',
    { class: 'btn sm sec', title: '返回任务列表', onclick: () => app.setFocusTask(null) },
    '← 列表',
  )

  const body = h(
    'div',
    { class: 'content' },
    directNotice,
    h(
      'div',
      { class: 'grid-wrap' },
      h('div', { class: 'grid-head' }, legend, chunkMeta),
      grid.el,
    ),
    h(
      'div',
      { class: 'contrib' },
      h(
        'div',
        { class: 'sec-head', style: { marginBottom: '0' } },
        h('div', { class: 'lbl-cn' }, '各链路贡献'),
        h('div', { class: 'meta' }, '按字节占比'),
      ),
      contribBar,
      contribRows,
    ),
    h(
      'div',
      { class: 'tbl' },
      h(
        'div',
        { class: 'thead cols-dl' },
        h('div', null, '链路'),
        h('div', null, '进度'),
        h('div', null, '占比'),
        h(
          'div',
          {
            title:
              '峰值按 1 秒窗口统计。分块下载是整块记账，窗口再短会把连续落地的几块叠加成超过物理带宽的假尖峰。',
          },
          '峰值',
        ),
        h('div', null, '平均'),
        h('div', null, '已下载'),
      ),
      tblBody,
    ),
    h(
      'div',
      null,
      h(
        'div',
        { class: 'sec-head' },
        h('div', { class: 'lbl-cn' }, '连接明细'),
        h('div', { class: 'meta' }, '按链路分配的并发流'),
      ),
      streamBody,
    ),
  )

  /**
   * 空状态节点必须常驻 DOM：旧实现用 replace(scroll, emptyState()) 会永久
   * 销毁 body（含分块网格/贡献表）。任务完成后进入空状态，下一任务出现时
   * 只更新了文件头，body 已不存在 —— 表现为"头部有进度、内容区却提示无任务"。
   * 改为持久节点 + display 切换，两个状态可反复互切。
   */
  const emptyEl = emptyState()
  emptyEl.style.display = 'none'
  const scroll = h('div', { class: 'view-scroll' }, body, emptyEl)

  const el = h(
    'section',
    { class: 'view', id: 'p2' },
    truncatedNotice,
    egressNotice,
    listView,
    h('div', { class: 'file-head' }, backBtn, ext, h('div', null, name, meta), h('div', { class: 'rt' }, h('div', { class: 'lbl-cn', style: { marginBottom: '5px' } }, '当前速率'), bigSpeed, rateExtra)),
    scroll,
    footbar,
  )

  /** v4.52：数据面运行中但出口池全部冷却时，Core 会拒绝接管并回退浏览器。
   *  该提示与是否有任务无关（被拒绝的下载不会出现在 download.list），故在
   *  update 开头无条件计算。返回 null 表示链路正常或未运行。 */
  function egressBlockReason(s: Snapshot): string | null {
    const c = s.core
    const running = c.proxy?.running || c.tunnel?.running
    if (!running) return null
    const eg = c.proxy?.egress ?? c.tunnel?.egress
    if (!eg || eg.length === 0) return null
    if (!eg.every((e) => e.cooling)) return null
    const names = eg.map((e) => e.name).join('、')
    return `所选链路（${names}）全部处于冷却/故障状态，Core 已拒绝接管，下载已交回浏览器原生通道（文件不会丢失）。请在「设置 → 流量入口」恢复链路或勾选其他可用网卡后重试。`
  }

  /** 任务卡片：整卡可点进入详情；终态卡右侧提供单条「删除」。 */
  function taskCard(t: DownloadTask, active: boolean): HTMLElement {
    const terminal = TERMINAL_STATUS.has(t.status)
    const pctVal = progressPct(t.doneBytes, t.totalBytes, t.status === 'complete')
    const open = (): void => app.setFocusTask(t.id)
    const card = h(
      'div',
      {
        class: `task-card${active ? ' on' : ''}`,
        role: 'button',
        tabindex: '0',
        title: `${t.name} · 点击查看详情`,
        onclick: open,
        onkeydown: (e: KeyboardEvent) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault()
            open()
          }
        },
      },
      h('div', { class: 'ex' }, t.ext),
      h(
        'div',
        { class: 'mid' },
        h('div', { class: 'nm' }, t.name),
        h(
          'div',
          { class: 'meta' },
          `${fmtBytes(t.doneBytes)} / ${fmtBytes(t.totalBytes)} · ${STATUS_LABEL[t.status] ?? t.status}`,
        ),
        h('div', { class: 'bar' }, h('i', { style: { width: `${pctVal}%` } })),
      ),
      h(
        'div',
        { class: 'rt' },
        h('div', { class: 'pct' }, `${pctVal}%`),
        h('div', { class: 'sp' }, terminal ? '' : fmtSpeed(t.speed)),
      ),
      // 只有终态才允许删除：活跃任务必须先在详情页取消，
      // 否则 Core 仍在写盘而列表已经失去这条任务的句柄。
      terminal
        ? h(
            'button',
            {
              class: 'btn sm dgr card-del',
              title: '从列表清除这条任务（不删除已下载的文件）',
              onclick: (e: MouseEvent) => {
                e.stopPropagation()
                app.source.clearDownload(t.id)
              },
            },
            '删除',
          )
        : null,
    )
    return card
  }

  /** 列表视图：任务表为空时用空态占位（与详情页空态同款视觉）。 */
  function renderList(list: DownloadTask[], activeId: string | null): void {
    const done = list.filter((t) => TERMINAL_STATUS.has(t.status)).length
    listMeta.textContent = `${list.length} 项 · 进行中 ${list.length - done} · 已完成 ${done}`
    clearAllBtn.style.display = done > 0 ? '' : 'none'
    if (list.length === 0) {
      taskCards.replaceChildren(emptyState())
      return
    }
    taskCards.replaceChildren(...list.map((t) => taskCard(t, t.id === activeId)))
  }

  function update(s: Snapshot): void {
    const blockReason = egressBlockReason(s)
    if (blockReason) {
      egressNotice.textContent = blockReason
      egressNotice.style.display = ''
    } else {
      egressNotice.style.display = 'none'
    }
    truncatedNotice.style.display = s.downloadsTruncated ? '' : 'none'
    // 有进行中任务时优先展示；否则展示最近完成的任务，供用户回看聚合统计。
    // 旧实现用 status !== 'complete' 过滤，任务一完成就显示空状态，无法查看
    // 每出口字节/分块/链路贡献等聚合证据。
    const downloads = s.tasks.filter((t) => t.kind === 'download') as DownloadTask[]
    // 从总览任务卡跳转时优先选中用户点击的那条。
    // 选中态**持久**（不再一次性消费）：详情页每秒重算，一次性 focus 会在
    // 第二次更新后回退到 downloads[0]，表现为「点第二个却显示第一个」。
    const focusId = app.focusedTaskId
    const focused = focusId ? downloads.find((t) => t.id === focusId) : undefined
    // 选中任务已被清理：释放选中，避免详情页停在一个已不存在的任务上。
    if (focusId && !focused) app.setFocusTask(null)
    // v4.81：列表恒常渲染（返回时无需重建），详情只在有聚焦项时显示。
    renderList(downloads, focused?.id ?? null)
    const inDetail = !!focused
    listView.style.display = inDetail ? 'none' : ''
    const fileHead = el.querySelector<HTMLElement>('.file-head')!
    fileHead.style.display = inDetail ? '' : 'none'
    scroll.style.display = inDetail ? '' : 'none'
    footbar.style.display = inDetail ? '' : 'none'
    if (!inDetail) {
      current = null
      emptyEl.style.display = 'none'
      return
    }
    const dl = focused
    current = dl
    body.style.display = ''
    emptyEl.style.display = 'none'

    const isDone = dl.status === 'complete'
    // N-20：失败是终态，不应继续显示速率/剩余时间，也不应提供暂停/取消。
    const isError = dl.status === 'error'
    const shareName = (id: LinkId | null): string =>
      dl.direct
        ? '直连（入口未启用）'
        : id
          ? (s.links.find((x) => x.id === id)?.name ?? linkLabel(id))
          : '未归属'
    directNotice.style.display = dl.direct ? '' : 'none'
    ext.textContent = dl.ext
    name.textContent = dl.name
    const ratio = progressPct(dl.doneBytes, dl.totalBytes, isDone)
    const remainSec = dl.speed > 0 ? (dl.totalBytes - dl.doneBytes) / (dl.speed * 1024 * 1024) : 0
    meta.textContent =
      `${fmtBytes(dl.doneBytes)} / ${fmtBytes(dl.totalBytes)} · ${ratio}%` +
      (isError
        ? ' · 失败'
        : isDone
          ? ' · 已完成'
          : dl.status === 'paused'
            ? ' · 已暂停'
            : ` · 剩余 ${fmtRemain(remainSec) || '—'}`)

    // 峰值/平均：任务完成后「当前速率」归零，这里给出本次实际表现。
    const peak = dl.peakSpeed ?? 0
    const avg = dl.avgSpeed ?? 0
    rateExtra.textContent =
      peak > 0 || avg > 0
        ? `${peak > 0 ? `峰值 ${fmtSpeed(peak)}` : ''}${peak > 0 && avg > 0 ? ' · ' : ''}${avg > 0 ? `平均 ${fmtSpeed(avg)}` : ''}`
        : ''

    const sp = splitSpeed(isDone || isError || dl.status === 'paused' ? 0 : dl.speed)
    replace(bigSpeed, sp.v, h('small', null, sp.u))

    // 图例：链路身份色 + 审查项 16 要求的三态说明（未开始/下载中/已完成）
    replace(
      legend,
      ...s.links
        .filter((l) => l.enabled)
        .map((l) => h('span', null, h('i', { style: { background: linkColor(l.id) } }), l.name)),
      h('span', { class: 'lg-state' }, h('i', { class: 'pending' }), '未开始'),
      h('span', { class: 'lg-state' }, h('i', { class: 'active' }), '下载中'),
      h('span', { class: 'lg-state' }, h('i', { class: 'done' }), '已完成'),
    )
    const chunkMb = dl.chunks.length > 0 ? dl.totalBytes / dl.chunks.length / (1024 * 1024) : 0
    chunkMeta.textContent = `${dl.chunks.length} 块${chunkMb > 0 ? ` · 约 ${chunkMb.toFixed(1)} MB/块` : ''}`

    grid.update(dl.chunks)

    // 贡献
    const totalBytes = dl.shares.reduce((a, b) => a + b.bytes, 0) || 1
    replace(
      contribBar,
      ...dl.shares.map((sh) =>
        h('i', { style: { width: `${pct(sh.bytes, totalBytes)}%`, background: linkColor(sh.id) } }),
      ),
    )
    replace(
      contribRows,
      ...dl.shares.map((sh) => {
        const prefix = sh.estimated ? '≈' : ''
        return h(
          'div',
          { class: 'crow' },
          h('i', { style: { background: linkColor(sh.id) } }),
          shareName(sh.id),
          h('span', { class: 'r' }, `${prefix}${fmtBytes(sh.bytes)} · ${pct(sh.bytes, totalBytes)}%`),
        )
      }),
    )

    // 表格
    replace(
      tblBody,
      ...dl.shares.map((sh) => {
        const share = pct(sh.bytes, totalBytes)
        const prefix = sh.estimated ? '≈' : ''
        return h(
          'div',
          { class: 'trow cols-dl' },
          h(
            'div',
            { class: 'cell-name' },
            h('i', { style: { background: linkColor(sh.id) } }),
            h('span', { class: 'txt' }, shareName(sh.id)),
            h('span', { class: 'streampill' }, `${sh.streams} 流`),
          ),
          h(
            'div',
            null,
            h(
              'div',
              { class: 'bar' + (sh.id === 'b' ? ' b' : '') },
              h('i', { style: { width: `${share}%` } }),
            ),
          ),
          h('div', { class: 'cell-num hi' }, `${share}%`),
          // 峰值/平均：已完成任务 speed 归零，这两列才是"加速效果"的证据。
          // 旧 Core 不上报时显示 "—"，不拿 0.0 冒充实测。
          h('div', { class: 'cell-num' }, sh.peakSpeed > 0 ? fmtSpeed(sh.peakSpeed) : '—'),
          h('div', { class: 'cell-num' }, sh.avgSpeed > 0 ? fmtSpeed(sh.avgSpeed) : '—'),
          h('div', { class: 'cell-num' }, `${prefix}${fmtBytes(sh.bytes)}`),
        )
      }),
    )

    // 连接明细：块大小按 total/chunks 真实推算；引擎不逐流上报字节范围，
    // 只展示可证实的块序号与出口，不再写死「206 · 8 MB」。
    replace(
      streamBody,
      ...dl.streams.map((st) =>
        h(
          'div',
          { class: 'srow2' },
          h(
            'div',
            { class: 'ln' },
            h('i', { style: { background: linkColor(st.link) } }),
            shareName(st.link),
          ),
          h('div', null, `Stream #${st.id}`),
          h('div', { class: 'd' }, `Chunk #${st.chunk} · 分块范围请求`),
          h('div', { class: 'r', style: { color: linkText(st.link) } }, fmtSpeed(st.speed)),
        ),
      ),
    )

    footHint.textContent = isError
      ? `失败${dl.error ? `：${dl.error}` : ''}`
      : isDone
        ? `已完成 · 保存于 ${dl.savePath}`
        : `保存到 ${dl.savePath}${dl.resumable ? ' · 可续传' : ''}`
    // 已完成/失败任务只供回看，暂停/取消对其无意义，隐藏避免误触下发 RPC。
    // 真实接管任务（fromCore）的暂停/继续尚未下发 Core（协议无 download.pause），
    // 显示出来只会造成「点了没反应、1 秒后被 probe 覆盖」的假操作，故对真实任务
    // 隐藏暂停，仅保留已真实生效的取消（复审 N-11）。
    const canPause = !isDone && !isError && !dl.fromCore
    pauseBtn.style.display = canPause ? '' : 'none'
    cancelBtn.style.display = isDone || isError ? 'none' : ''
    // 完成态：暂停/取消无意义，显示「打开文件夹」主操作。
    openFolderBtn.style.display = isDone && !!dl.savePath ? '' : 'none'
    pauseBtn.textContent = dl.status === 'paused' ? '继续' : '暂停'
    pauseBtn.onclick = () => {
      if (dl.status === 'paused') app.source.resumeDownload(dl.id)
      else app.source.pauseDownload(dl.id)
    }
  }

  return { el, update }
}
