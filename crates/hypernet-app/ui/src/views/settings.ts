/** P5 设置：链路管理 / 下载阈值 / 下载行为 / 流量入口 / 服务与权限 / 外观。 */

import { h, replace } from '../lib/dom'
import { app } from '../lib/app'
import { linkColor } from '../lib/link'
import { fmtSpeed } from '../lib/format'
import type { LinkId, Snapshot } from '../lib/types'
import type { View } from './types'

const THRESHOLD_MIN = 10
const THRESHOLD_MAX = 1024

function weightSeg(current: number, onChange: (w: number) => void): HTMLElement {
  const seg = h('div', { class: 'seg' })
  for (const w of [1, 2, 3]) {
    seg.append(
      h(
        'button',
        {
          class: w === current ? 'on' : '',
          onclick: (e: Event) => {
            e.stopPropagation()
            onChange(w)
          },
        },
        `${w}×`,
      ),
    )
  }
  return seg
}


function concurrencySeg(current: number, onChange: (v: number) => void): HTMLElement {
  const seg = h('div', { class: 'seg' })
  for (const n of [4, 8, 16]) {
    seg.append(
      h(
        'button',
        {
          class: n === current ? 'on' : '',
          onclick: (e: Event) => {
            e.stopPropagation()
            onChange(n)
          },
        },
        String(n),
      ),
    )
  }
  return seg
}

function switchEl(on: boolean, onChange: (v: boolean) => void): HTMLElement {
  const sw = h('button', { class: `sw${on ? ' on' : ''}`, 'aria-label': '启用/停用' }, h('i'))
  sw.addEventListener('click', (e) => {
    e.stopPropagation()
    onChange(!sw.classList.contains('on'))
  })
  return sw
}

export function createSettings(): View {
  const linkRows = h('div', { class: 'panel-body' })
  const linkMeta = h('div', { class: 'meta' })

  // 阈值
  const thValue = h('div', { class: 'meta' }, '100 MB')
  const sliderFill = h('div', { class: 'fill', style: { width: '0%' } })
  const sliderKnob = h('div', { class: 'knob', style: { left: '0%' } })
  const slider = h('div', { class: 'slider', style: { cursor: 'default' } }, sliderFill, sliderKnob)
  const thMin = h('span', null, `${THRESHOLD_MIN} MB`)
  const thMax = h('span', null, `${THRESHOLD_MAX} MB`)

  let threshold = 100

  function paintThreshold(): void {
    const ratio = (threshold - THRESHOLD_MIN) / (THRESHOLD_MAX - THRESHOLD_MIN)
    const p = `${(ratio * 100).toFixed(1)}%`
    sliderFill.style.width = p
    sliderKnob.style.left = p
    thValue.textContent = `${threshold} MB`
  }

  slider.addEventListener('click', (e: MouseEvent) => {
    const rect = slider.getBoundingClientRect()
    const ratio = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width))
    const raw = THRESHOLD_MIN + ratio * (THRESHOLD_MAX - THRESHOLD_MIN)
    threshold = Math.max(THRESHOLD_MIN, Math.round(raw / 10) * 10)
    paintThreshold()
  })

  // 主题分段
  const themeSeg = h('div', { class: 'seg' })
  const themeOpts: { id: 'light' | 'dark' | 'system'; label: string }[] = [
    { id: 'light', label: '浅色' },
    { id: 'dark', label: '深色' },
    { id: 'system', label: '系统' },
  ]
  for (const o of themeOpts) {
    themeSeg.append(
      h('button', { class: '', onclick: () => app.setTheme(o.id) }, o.label),
    )
  }
  function paintTheme(): void {
    const btns = themeSeg.querySelectorAll('button')
    themeOpts.forEach((o, i) => btns[i].classList.toggle('on', app.theme === o.id))
  }
  app.onTheme(() => paintTheme())
  paintTheme()

  // 服务状态
  const coreTag = h('span', { class: 'tag a' }, '运行中')
  const tunnelTag = h('span', { class: 'tag' }, '已停止')
  const tunnelBtn = h('button', { class: 'btn small', onclick: () => void toggleTunnel() }, '启动')
  const tunnelNote = h('div', { class: 'ds' }, '')
  let tunnelBusy = false
  let tunnelError = ''

  // ---- E1 系统代理（HTTP/HTTPS，HKCU）----
  const SYS_PROXY_KEY = 'hypernet.sysproxy'
  const SYS_PROXY_PORT_KEY = 'hypernet.sysproxy.port'
  const storedPort = Number(localStorage.getItem(SYS_PROXY_PORT_KEY) || '8080')
  let sysProxyPort =
    Number.isInteger(storedPort) && storedPort >= 1024 && storedPort <= 65535 ? storedPort : 8080
  let sysProxyOn = localStorage.getItem(SYS_PROXY_KEY) === '1'
  let sysProxyBusy = false
  const sysProxyPortInput = h('input', {
    type: 'number',
    min: '1024',
    max: '65535',
    value: String(sysProxyPort),
    'aria-label': '系统代理端口',
    style: {
      width: '76px',
      background: 'var(--panel-2)',
      color: 'var(--text)',
      border: '1px solid var(--line)',
      borderRadius: '4px',
      padding: '2px 4px',
    },
  }) as HTMLInputElement
  sysProxyPortInput.addEventListener('change', () => {
    const p = Number(sysProxyPortInput.value)
    if (Number.isInteger(p) && p >= 1024 && p <= 65535) {
      sysProxyPort = p
      localStorage.setItem(SYS_PROXY_PORT_KEY, String(p))
    } else {
      sysProxyPortInput.value = String(sysProxyPort)
    }
  })
  const sysProxyStatus = h(
    'div',
    { class: 'ds', style: { marginTop: '4px', lineHeight: '1.5' } },
    sysProxyOn
      ? `已启用 · 127.0.0.1:${sysProxyPort}（HTTP/HTTPS）`
      : '未启用 · HTTP/HTTPS 走系统代理',
  )

  // 首次启动从配置文件/环境变量读取默认端口（用户手动改过则以本地值为准）
  void (async () => {
    try {
      const mod = await import('@tauri-apps/api/core')
      const cfg = await mod.invoke<{ proxy_port: number }>('engine_config')
      if (
        !localStorage.getItem(SYS_PROXY_PORT_KEY) &&
        Number.isInteger(cfg.proxy_port) &&
        cfg.proxy_port >= 1024 &&
        cfg.proxy_port <= 65535
      ) {
        sysProxyPort = cfg.proxy_port
        sysProxyPortInput.value = String(sysProxyPort)
        sysProxyStatus.textContent = sysProxyOn
          ? `已启用 · 127.0.0.1:${sysProxyPort}（HTTP/HTTPS）`
          : '未启用 · HTTP/HTTPS 走系统代理'
      }
    } catch {
      /* 配置读取失败时保留默认 8080 */
    }
  })()
  const sysProxySw = switchEl(sysProxyOn, () => void toggleSysProxy())

  async function toggleSysProxy(): Promise<void> {
    if (sysProxyBusy) return
    const target = !sysProxyOn
    const port = Number(sysProxyPortInput.value)
    if (!Number.isInteger(port) || port < 1024 || port > 65535) {
      sysProxyStatus.textContent = '端口无效（1024-65535）'
      sysProxySw.classList.toggle('on', sysProxyOn)
      return
    }
    sysProxyPort = port
    localStorage.setItem(SYS_PROXY_PORT_KEY, String(port))
    sysProxyBusy = true
    sysProxySw.classList.toggle('on', target)
    sysProxyStatus.textContent = target ? '正在启用…' : '正在关闭…'
    try {
      const mod = await import('@tauri-apps/api/core')
      if (target) {
        const started = await mod.invoke<{ ok: boolean; error?: string }>('proxy_start', {
          port,
        })
        if (!started.ok) throw new Error(started.error || '代理启动失败')
        await mod.invoke('system_proxy_enable', { port })
      } else {
        await mod.invoke('system_proxy_disable')
        await mod.invoke('proxy_stop')
      }
      sysProxyOn = target
      localStorage.setItem(SYS_PROXY_KEY, target ? '1' : '0')
      sysProxyStatus.textContent = target
        ? `已启用 · 127.0.0.1:${port}（HTTP/HTTPS）`
        : '未启用 · HTTP/HTTPS 走系统代理'
    } catch (e) {
      sysProxySw.classList.toggle('on', sysProxyOn)
      sysProxyStatus.textContent = `切换失败：${e instanceof Error ? e.message : String(e)}`
    } finally {
      sysProxyBusy = false
    }
  }

  async function toggleTunnel(): Promise<void> {
    if (tunnelBusy) return
    tunnelBusy = true
    tunnelBtn.textContent = '…'
    // TUN 启动失败最常见的原因是 Core 进程（不是 UI）没提权。旧实现把
    // 错误静默吞掉，用户只看到"开关没反应"，无法自行排障。
    tunnelError = ''
    try {
      const mod = await import('@tauri-apps/api/core')
      const running = app.snapshot.core.tunnel?.running === true
      const cmd = running ? 'tunnel_stop' : 'tunnel_start'
      const rpc: { ok?: boolean; error?: string } = await mod.invoke(cmd)
      if (rpc && rpc.ok === false && rpc.error) tunnelError = rpc.error
    } catch (e) {
      tunnelError = e instanceof Error ? e.message : String(e)
    }
    tunnelBusy = false
    tunnelBtn.textContent = app.snapshot.core.tunnel?.running === true ? '停止' : '启动'
    paintTunnelError()
  }

  /** 把 TUN 启动失败原因直接显示在设置页（不 silent 吞错）。 */
  function paintTunnelError(): void {
    if (!tunnelError) {
      tunnelNote.textContent = ''
      tunnelNote.style.color = ''
      return
    }
    tunnelTag.textContent = '启动失败'
    tunnelTag.className = 'tag b'
    tunnelTag.title = tunnelError
    tunnelNote.textContent = tunnelError
    tunnelNote.style.color = '#ff8a8a'
  }
  const pipeTag = h('span', { class: 'tag a' }, '已连接')
  // 出口池健康行（P1）：每出口 busy/冷却状态，由 tunnel.status 的 egress 快照驱动
  const egressDs = h('div', { class: 'ds' }, '出口池未运行')

  const left = h(
    'div',
    { class: 'col' },
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl' }, '链路管理'), linkMeta),
      linkRows,
    ),
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl' }, '下载接管阈值'), thValue),
      h(
        'div',
        { class: 'panel-body' },
        slider,
        h('div', { style: { display: 'flex', justifyContent: 'space-between', fontFamily: 'var(--font-mono)', fontSize: '8.5px', color: 'var(--text-tertiary)', letterSpacing: '.06em' } }, thMin, thMax),
        h(
          'div',
          { style: { fontSize: '11px', color: 'var(--text-secondary)', lineHeight: '1.55' } },
          '小于阈值由浏览器原生下载；大于阈值由 HyPerNet 接管并多链路分块。',
        ),
      ),
    ),
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl' }, '下载行为')),
      h(
        'div',
        { class: 'panel-body' },
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '每服务器并发流'), h('div', { class: 'ds' }, '单条链路内的并行连接数')),
          h('div', { class: 'rt' }, concurrencySeg(8, () => void 0)),
        ),
        h(
          'div',
          { class: 'field' },
          h('div', { class: 'fl' }, '保存位置'),
          h('div', { class: 'inp' }, h('input', { value: 'D:\\Downloads', readonly: true, 'aria-label': '保存位置' }), h('div', { class: 'rt' }, '更改')),
        ),
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '完成后打开文件夹'), h('div', { class: 'ds' }, '仅对下载接管任务生效')),
          h('div', { class: 'rt' }, switchEl(true, () => void 0)),
        ),
      ),
    ),
  )

  const right = h(
    'div',
    { class: 'col' },
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl' }, '流量入口模式'), h('div', { class: 'meta', style: { color: 'var(--link-a-text)' } }, '推荐 E1')),
      h(
        'div',
        { class: 'panel-body' },
        h(
          'div',
          { class: 'srow', style: { alignItems: 'flex-start' } },
          h(
            'div',
            { style: { flex: '1' } },
            h('div', { class: 'nm', style: { display: 'flex', alignItems: 'center', gap: '8px' } }, '系统代理', h('span', { class: 'tag a' }, 'E1 推荐')),
            h('div', { class: 'ds', style: { marginTop: '5px', lineHeight: '1.5' } }, '无需管理员 · 覆盖 WinINET 的 HTTP/HTTPS'),
            h(
              'div',
              { class: 'ds', style: { marginTop: '4px', display: 'flex', alignItems: 'center' } },
              '代理端口',
              sysProxyPortInput,
              '· 出口按候选网卡自动选择',
            ),
            sysProxyStatus,
          ),
          h('div', { class: 'rt' }, sysProxySw),
        ),
        h(
          'div',
          { class: 'srow', style: { alignItems: 'flex-start', opacity: '0.7' } },
          h(
            'div',
            { style: { flex: '1' } },
            h('div', { class: 'nm', style: { display: 'flex', alignItems: 'center', gap: '8px' } }, '系统级 TUN', h('span', { class: 'tag' }, 'E2')),
            h('div', { class: 'ds', style: { marginTop: '5px', lineHeight: '1.5' } }, 'Wintun 虚拟网卡 + 定向路由 · 需 Core 服务'),
          ),
          h('div', { class: 'rt' }, switchEl(false, () => void 0)),
        ),
        h(
          'div',
          { class: 'srow', style: { alignItems: 'flex-start', opacity: '0.7' } },
          h(
            'div',
            { style: { flex: '1' } },
            h('div', { class: 'nm', style: { display: 'flex', alignItems: 'center', gap: '8px' } }, 'WFP 进程重定向', h('span', { class: 'tag' }, 'E3')),
            h('div', { class: 'ds', style: { marginTop: '5px', lineHeight: '1.5' } }, 'Callout 驱动 · 精确到进程 · P2 阶段评估'),
          ),
          h('div', { class: 'rt' }, switchEl(false, () => void 0)),
        ),
      ),
    ),
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl' }, '服务与权限'), h('div', { class: 'meta', style: { color: 'var(--link-a-text)' } }, '健康')),
      h(
        'div',
        { class: 'panel-body' },
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, 'HyPerNet Core'), h('div', { class: 'ds' }, 'SYSTEM · 自动启动')),
          h('div', { class: 'rt' }, coreTag),
        ),
        h(
          'div',
          { class: 'srow' },
          h(
            'div',
            null,
            h('div', { class: 'nm' }, '数据面（TUN + 分流）'),
            h('div', { class: 'ds' }, 'tun2socks + Wintun + /1 路由 · 经 Core 托管'),
          ),
          h('div', { class: 'rt' }, tunnelTag, tunnelBtn),
          tunnelNote,
        ),
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '出口池健康'), egressDs),
        ),
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '命名管道'), h('div', { class: 'ds' }, '\\\\.\\pipe\\hypernet-core · DACL 已加固')),
          h('div', { class: 'rt' }, pipeTag),
        ),
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '开机自启'), h('div', { class: 'ds' }, '最小化到托盘')),
          h('div', { class: 'rt' }, switchEl(true, () => void 0)),
        ),
      ),
    ),
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl' }, '外观')),
      h(
        'div',
        { class: 'panel-body' },
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '主题'), h('div', { class: 'ds' }, '跟随系统或手动指定')),
          h('div', { class: 'rt' }, themeSeg),
        ),
      ),
    ),
  )

  const el = h(
    'section',
    { class: 'view', id: 'p5' },
    h('div', { class: 'view-scroll' }, h('div', { class: 'content' }, h('div', { class: 'settings' }, left, right))),
  )

  paintThreshold()

  function update(s: Snapshot): void {
    // 系统代理可能被后台守卫关闭（Core 退出/代理停止），保持开关同步
    const sysOn = localStorage.getItem(SYS_PROXY_KEY) === '1'
    if (sysOn !== sysProxyOn) {
      sysProxyOn = sysOn
      sysProxySw.classList.toggle('on', sysOn)
      sysProxyStatus.textContent = sysOn
        ? `已启用 · 127.0.0.1:${sysProxyPort}（HTTP/HTTPS）`
        : '未启用 · HTTP/HTTPS 走系统代理'
    }
    linkMeta.textContent = `${s.links.length} 张网卡`
    replace(
      linkRows,
      ...s.links.map((l) =>
        h(
          'div',
          { class: 'srow', style: { opacity: l.up ? '1' : '0.55' } },
          h('i', { style: { background: linkColor(l.id), width: '6px', height: '6px', borderRadius: '50%', display: 'block', flex: 'none' } }),
          h(
            'div',
            { style: { minWidth: '0' } },
            h('div', { class: 'nm' }, l.name),
            h('div', { class: 'ds' }, `${l.ipv4 ?? '无地址'} · IfIndex ${l.ifIndex}`),
          ),
          h(
            'div',
            { class: 'rt' },
            weightSeg(l.weight, (w: number) => app.source.setLinkWeight(l.id as LinkId, w)),
            switchEl(l.enabled, (on: boolean) => app.source.setLinkEnabled(l.id as LinkId, on)),
          ),
        ),
      ),
    )

    coreTag.textContent = s.core.running ? '运行中' : '未运行'
    coreTag.className = 'tag ' + (s.core.running ? 'a' : '')
    // 数据面状态（真实探测回填）
    const t = s.core.tunnel
    const tRunning = t?.running === true
    tunnelTag.textContent = tRunning
      ? `运行中 · IfIndex ${t?.if_index}`
      : t?.error
        ? '错误'
        : '已停止'
    tunnelTag.className = 'tag ' + (tRunning ? 'a' : t?.error ? 'b' : '')
    tunnelTag.title = tRunning === false && t?.error ? t.error : tunnelError
    tunnelBtn.textContent = tRunning ? '停止' : '启动'
    pipeTag.textContent = s.core.running ? '已连接' : '断开'
    pipeTag.className = 'tag ' + (s.core.running ? 'a' : '')
    // 出口池健康（真实快照回填）
    const eg = t?.egress
    if (eg && eg.length > 0) {
      egressDs.textContent = eg
        .map((e) => {
          const rate = fmtSpeed((e.bytes_per_sec ?? 0) / (1024 * 1024))
          const base = `${e.name}(${e.if_index}) 活跃 ${e.busy} · ${rate}`
          if (e.cooling) return `${base} · 冷却 ${Math.ceil(e.cooldown_left_ms / 1000)}s`
          return e.consec_fail > 0 ? `${base} · 失败 ${e.consec_fail} 次` : `${base} · 正常`
        })
        .join('  /  ')
    } else {
      egressDs.textContent = '出口池未运行'
    }
  }

  return { el, update }
}
