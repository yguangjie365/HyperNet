/** P2 下载接管：文件头 + 分块网格 + 链路贡献 + 链路表格 + 连接明细。 */

import { h, replace } from '../lib/dom'
import { app } from '../lib/app'
import { fmtBytes, fmtSpeed, pct, splitSpeed } from '../lib/format'
import { linkColor, linkLabel, linkText } from '../lib/link'
import type { DownloadTask, Snapshot } from '../lib/types'
import { createBlockGrid } from '../components/blockGrid'
import type { View } from './types'

function emptyState(): HTMLElement {
  return h(
    'div',
    { class: 'empty' },
    h('div', { class: 't' }, '当前没有进行中的下载接管任务'),
    h('div', { class: 'meta' }, '浏览器扩展检测到 ≥ 100 MB 的下载时会自动接管'),
  )
}

export function createDownloads(): View {
  const grid = createBlockGrid()

  const ext = h('div', { class: 'ext' }, 'FILE')
  const name = h('div', { class: 'nm' }, '—')
  const meta = h('div', { class: 'meta' }, '')
  const bigSpeed = h('div', { class: 'big' })

  const legend = h('div', { class: 'legend' })
  const chunkMeta = h('div', { class: 'meta' })

  const contribBar = h('div', { class: 'cbar' })
  const contribRows = h('div', { style: { display: 'flex', flexDirection: 'column', gap: '7px' } })

  const tblBody = h('div')
  const streamBody = h('div', { class: 'streams' })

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
  const footbar = h('div', { class: 'footbar' }, footHint, h('div', { class: 'sp' }), pauseBtn, cancelBtn)

  let current: DownloadTask | null = null

  const body = h(
    'div',
    { class: 'content' },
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
        h('div', { class: 'lbl' }, '各链路贡献'),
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
        h('div', null, '速率'),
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
        h('div', { class: 'lbl' }, '连接明细'),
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
    h('div', { class: 'file-head' }, ext, h('div', null, name, meta), h('div', { class: 'rt' }, h('div', { class: 'lbl', style: { marginBottom: '5px' } }, '当前速率'), bigSpeed)),
    scroll,
    footbar,
  )

  function update(s: Snapshot): void {
    // 有进行中任务时优先展示；否则展示最近完成的任务，供用户回看聚合统计。
    // 旧实现用 status !== 'complete' 过滤，任务一完成就显示空状态，无法查看
    // 每出口字节/分块/链路贡献等聚合证据。
    const downloads = s.tasks.filter((t) => t.kind === 'download') as DownloadTask[]
    const dl = downloads.find((t) => t.status === 'active' || t.status === 'paused') ?? downloads[0]

    if (!dl) {
      current = null
      body.style.display = 'none'
      emptyEl.style.display = ''
      el.querySelector<HTMLElement>('.file-head')!.style.display = 'none'
      footbar.style.display = 'none'
      return
    }

    current = dl
    body.style.display = ''
    emptyEl.style.display = 'none'
    el.querySelector<HTMLElement>('.file-head')!.style.display = ''
    footbar.style.display = ''

    const isDone = dl.status === 'complete'
    // N-20：失败是终态，不应继续显示速率/剩余时间，也不应提供暂停/取消。
    const isError = dl.status === 'error'
    ext.textContent = dl.ext
    name.textContent = dl.name
    const ratio = pct(dl.doneBytes, dl.totalBytes)
    const remainSec = dl.speed > 0 ? (dl.totalBytes - dl.doneBytes) / (dl.speed * 1024 * 1024) : 0
    meta.textContent =
      `${fmtBytes(dl.doneBytes)} / ${fmtBytes(dl.totalBytes)} · ${ratio}%` +
      (isError
        ? ' · 失败'
        : isDone
          ? ' · 已完成'
          : dl.status === 'paused'
            ? ' · 已暂停'
            : remainSec > 0
              ? ` · 剩余 ${Math.ceil(remainSec / 60)}m`
              : '')

    const sp = splitSpeed(isDone || isError || dl.status === 'paused' ? 0 : dl.speed)
    replace(bigSpeed, sp.v, h('small', null, sp.u))

    // 图例
    replace(
      legend,
      ...s.links
        .filter((l) => l.enabled)
        .map((l) => h('span', null, h('i', { style: { background: linkColor(l.id) } }), l.name)),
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
        const l = s.links.find((x) => x.id === sh.id)
        return h(
          'div',
          { class: 'crow' },
          h('i', { style: { background: linkColor(sh.id) } }),
          l?.name ?? linkLabel(sh.id),
          h('span', { class: 'r' }, `${fmtBytes(sh.bytes)} · ${pct(sh.bytes, totalBytes)}%`),
        )
      }),
    )

    // 表格
    replace(
      tblBody,
      ...dl.shares.map((sh) => {
        const l = s.links.find((x) => x.id === sh.id)
        const share = pct(sh.bytes, totalBytes)
        return h(
          'div',
          { class: 'trow cols-dl' },
          h(
            'div',
            { class: 'cell-name' },
            h('i', { style: { background: linkColor(sh.id) } }),
            h('span', { class: 'txt' }, l?.name ?? linkLabel(sh.id)),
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
          h('div', { class: 'cell-num' }, fmtSpeed(sh.speed)),
          h('div', { class: 'cell-num' }, fmtBytes(sh.bytes)),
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
            s.links.find((x) => x.id === st.link)?.name ?? linkLabel(st.link),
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
    pauseBtn.textContent = dl.status === 'paused' ? '继续' : '暂停'
    pauseBtn.onclick = () => {
      if (dl.status === 'paused') app.source.resumeDownload(dl.id)
      else app.source.pauseDownload(dl.id)
    }
  }

  return { el, update }
}
