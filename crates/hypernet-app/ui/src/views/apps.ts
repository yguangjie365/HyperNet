/** P3 应用加速：连接级加速（不接管文件下载）的进程卡片、规则表、扩展通道。 */

import { h, icon, replace } from '../lib/dom'
import { fmtBytes, fmtSpeed, splitDuration, splitSpeed } from '../lib/format'
import { linkColor } from '../lib/link'
import type { AppTask, Snapshot } from '../lib/types'
import type { View } from './types'

const IC_PAD =
  '<line x1="6" y1="11" x2="10" y2="11"/><line x1="8" y1="9" x2="8" y2="13"/>' +
  '<line x1="15" y1="12" x2="15.01" y2="12"/><line x1="18" y1="10" x2="18.01" y2="10"/>' +
  '<path d="M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z"/>'
const IC_MONITOR = '<rect x="2" y="3" width="20" height="14" rx="2"/><line x1="8" y1="21" x2="16" y2="21"/><line x1="12" y1="17" x2="12" y2="21"/>'
const IC_INFO = '<circle cx="12" cy="12" r="9"/><path d="M12 11v5"/><circle cx="12" cy="7.8" r=".7" fill="currentColor" stroke="none"/>'

function appCard(variant: 'a' | 'b', name: string, app: 'steam' | 'wegame') {
  const nm = h('div', { class: 'nm' }, name)
  const exe = h('div', { class: 'exe' }, '—')
  const conn = h('div', { class: 'v' }, '0')
  const speed = h('div', { class: 'v' }, '—')
  const rules = h('div', { class: 'v' }, '0')

  const el = h(
    'div',
    { class: `app ${variant}` },
    h(
      'div',
      { class: 'hd' },
      h('div', { class: 'logo' }, icon(app === 'steam' ? IC_PAD : IC_MONITOR, 18, 1.7)),
      h('div', null, nm, exe),
    ),
    h(
      'div',
      { class: 'metrics' },
      h('div', { class: 'm' }, h('div', { class: 'k' }, '连接数'), conn),
      h('div', { class: 'm' }, h('div', { class: 'k' }, '速率'), speed),
      h('div', { class: 'm' }, h('div', { class: 'k' }, '命中规则'), rules),
    ),
  )

  function update(t: AppTask | undefined, tunnelRunning: boolean): void {
    if (!t || !t.running) {
      exe.textContent = t ? `${t.exe} · 未运行` : '未运行'
      conn.textContent = '0'
      replace(speed, '—')
      rules.textContent = '0'
      el.style.opacity = '0.6'
      return
    }
    el.style.opacity = '1'
    // 连接数真实，但要区分是否真的走了加速通路：
    // - 系统代理模式：进程连接对端为 127.0.0.1:proxy_port；
    // - TUN 模式：进程连接绑定 TUN 地址，字节记在 tun2socks 名下，
    //   应用自身 bytes_per_sec 为 0，不能据此判定"未加速"。
    const proxied = t.rules > 0
    const mode = proxied ? (tunnelRunning ? '（TUN 加速）' : '') : '（直连）'
    exe.textContent = `${t.exe} · 已运行${mode}`
    conn.textContent = String(t.connections)
    if (proxied && t.speed <= 0) {
      // TUN 下代理按 tun2socks PID 记账，应用名下无逐进程速率，宁可显示"—"
      // 也不显示 0，避免与"已加速"状态自相矛盾。
      replace(speed, '—')
    } else {
      const sp = splitSpeed(proxied ? t.speed : 0)
      replace(speed, sp.v, h('small', null, sp.u))
    }
    rules.textContent = String(t.rules)
  }

  return { el, update }
}


/** 就地更新「就绪 / 未连接」标记，避免每秒重建 DOM 丢失节点引用。 */
function paintOk(el: HTMLElement, ok: boolean, label?: string): void {
  const dot = el.querySelector('i')
  const txt = el.querySelector('span')
  if (dot) (dot as HTMLElement).style.background = ok ? 'var(--link-a)' : 'var(--neutral)'
  if (txt) (txt as HTMLElement).textContent = label ?? (ok ? '就绪' : '未连接')
  el.style.color = ok ? 'var(--link-a-text)' : 'var(--neutral-text)'
}

export function createApps(): View {
  const steamCard = appCard('a', 'Steam', 'steam')
  const wegameCard = appCard('b', 'WeGame', 'wegame')

  const ruleBody = h('div')

  const edgeOk = h('div', { class: 'ok' }, h('i'), h('span', null, '就绪'))
  const chromeOk = h('div', { class: 'ok' }, h('i'), h('span', null, '就绪'))
  const edgeSt = h('div', { class: 'st' }, '—')
  const chromeSt = h('div', { class: 'st' }, '—')

  const stat = {
    bytes: h('div', { class: 'v' }),
    conn: h('div', { class: 'v' }),
    avg: h('div', { class: 'v' }),
    hit: h('div', { class: 'v' }),
    dur: h('div', { class: 'v' }),
  }

  const content = h(
    'div',
    { class: 'content' },
    h(
      'div',
      null,
      h(
        'div',
        { class: 'sec-head' },
        h('div', { class: 'lbl-cn' }, '应用加速'),
        h('div', { class: 'meta' }, '连接级加速 · 不接管文件下载'),
      ),
      h('div', { class: 'app-cards' }, steamCard.el, wegameCard.el),
    ),
    h(
      'div',
      { class: 'note' },
      icon(IC_INFO, 14, 1.6),
      h(
        'div',
        null,
        h('b', null, '应用加速只做连接级出口分流'),
        '，不解析、不接管应用自身的文件下载。只有遵循系统代理的程序（如浏览器）会被加速；Steam / WeGame 自带网络栈、默认不读系统代理，需开启 TUN 全局分流才能覆盖——在此之前它们会如实显示为「直连 · 未加速」。',
      ),
    ),
    h(
      'div',
      null,
      h(
        'div',
        { class: 'sec-head' },
        h('div', { class: 'lbl-cn' }, '加速规则'),
        h('div', { class: 'meta' }, '按进程名匹配'),
      ),
      h(
        'div',
        { class: 'tbl' },
        h(
          'div',
          { class: 'thead cols-rules' },
          h('div', null, '进程'),
          h('div', { class: 'l' }, '出口策略'),
          h('div', { class: 'l' }, '连接数'),
          h('div', null, '状态'),
        ),
        ruleBody,
      ),
    ),
    h(
      'div',
      null,
      h(
        'div',
        { class: 'sec-head' },
        h('div', { class: 'lbl-cn' }, '浏览器接管通道'),
        h('div', { class: 'meta' }, 'Native Messaging'),
      ),
      h(
        'div',
        { class: 'ext-row' },
        h(
          'div',
          { class: 'ext-card' },
          h('div', { class: 'ic' }, icon('<circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3c3 3.5 3 14 0 18"/>', 14, 1.5)),
          h('div', null, h('div', { class: 'nm' }, 'Microsoft Edge'), edgeSt),
          edgeOk,
        ),
        h(
          'div',
          { class: 'ext-card' },
          h('div', { class: 'ic' }, icon('<circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="3.2"/><path d="M12 3v5.8M20 16l-5-2.9M4 16l5-2.9"/>', 14, 1.5)),
          h('div', null, h('div', { class: 'nm' }, 'Google Chrome'), chromeSt),
          chromeOk,
        ),
      ),
    ),
    h(
      'div',
      { class: 'stats' },
      h('div', { class: 's' }, h('div', { class: 'k' }, '经代理流量'), stat.bytes),
      h('div', { class: 's' }, h('div', { class: 'k' }, '当前连接'), stat.conn),
      h('div', { class: 's' }, h('div', { class: 'k' }, '平均速率'), stat.avg),
      h('div', { class: 's' }, h('div', { class: 'k' }, '命中规则'), stat.hit),
      h('div', { class: 's' }, h('div', { class: 'k' }, '加速时长'), stat.dur),
    ),
  )

  const el = h('section', { class: 'view', id: 'p3' }, h('div', { class: 'view-scroll' }, content))

  function update(s: Snapshot): void {
    const steam = s.tasks.find((t) => t.kind === 'app' && t.app === 'steam') as AppTask | undefined
    const wegame = s.tasks.find((t) => t.kind === 'app' && t.app === 'wegame') as AppTask | undefined
    const tunnelRunning = s.core.tunnel?.running === true
    steamCard.update(steam, tunnelRunning)
    wegameCard.update(wegame, tunnelRunning)

    replace(
      ruleBody,
      ...s.rules.map((r) => {
        // 状态判定用真实数据：未运行 / 在跑但直连（未走代理）/ 已加速。
        const running = r.running === true
        const proxied = (r.proxied ?? 0) > 0
        const tag = !running
          ? h('span', { class: 'tag' }, '未运行')
          : proxied
            ? h('span', { class: 'tag ok' }, '加速中')
            : h('span', { class: 'tag warn' }, '直连 · 未加速')
        return h(
          'div',
          { class: 'trow cols-rules' },
          h(
            'div',
            { class: 'cell-name' },
            h('i', { style: { background: r.link ? linkColor(r.link) : 'var(--neutral)' } }),
            h('span', { class: 'txt' }, r.exe),
            h('span', { class: 'streampill' }, r.enabled ? 'PROXY' : 'DIRECT'),
          ),
          h('div', { class: 'cell-left' }, r.strategy),
          h('div', { class: 'cell-left' }, String(r.connections)),
          h('div', { style: { textAlign: 'right' } }, tag),
        )
      }),
      // 审查项 13：规则表无数据时给出说明行，避免只剩表头。
      ...(s.rules.length === 0
        ? [h('div', { class: 'trow-empty' }, '暂无加速规则')]
        : []),
    )

    // 扩展通道：只报告可证实的事实（Native Messaging host 是否注册）。
    // 桌面端无法探测浏览器扩展自身是否启用，不再写死「v1.0.2 已启用」。
    const ext = s.extensions
    const hostState = (registered: boolean): string => {
      if (ext.probeFailed) return `检测失败${ext.probeError ? `：${ext.probeError}` : ''}`
      if (!ext.probed) return '检测中…'
      if (!registered) return '未注册 host'
      return ext.originConfigured ? 'host 已注册 · 已配置扩展 ID' : 'host 已注册 · 待配置扩展 ID'
    }
    edgeSt.textContent = hostState(ext.edge)
    chromeSt.textContent = hostState(ext.chrome)
    const okText = (registered: boolean): string =>
      ext.probeFailed ? '检测失败' : ext.probed && registered ? '就绪' : ext.probed ? '未注册' : '检测中'
    paintOk(edgeOk, ext.probed && ext.edge, okText(ext.edge))
    paintOk(chromeOk, ext.probed && ext.chrome, okText(ext.chrome))

    const bytes = fmtBytes(s.todayAppBytes).split(' ')
    replace(stat.bytes, bytes[0], h('small', null, bytes[1]))
    stat.conn.textContent = String(s.appConnections)
    const appSpeed = s.tasks.reduce((n, t) => n + (t.kind === 'app' && t.running ? t.speed : 0), 0)
    if (appSpeed <= 0 && s.rulesHit > 0) {
      // TUN 加速流量记在 tun2socks 名下，应用名下无逐进程速率；
      // 命中规则>0 却显示 0.0 MB/s 会误导，改为"—"。
      replace(stat.avg, '—')
    } else {
      const avg = fmtSpeed(appSpeed).split(' ')
      replace(stat.avg, avg[0], h('small', null, avg[1]))
    }
    stat.hit.textContent = String(s.rulesHit)
    const [d1, d2] = splitDuration(s.accelSeconds)
    replace(stat.dur, d1[0], h('small', null, d1[1]), ' ', d2[0], h('small', null, d2[1]))
  }

  return { el, update }
}
