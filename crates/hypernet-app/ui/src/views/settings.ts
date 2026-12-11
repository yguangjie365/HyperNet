/** P5 设置：链路管理 / 下载阈值 / 下载行为 / 流量入口 / 服务与权限 / 外观。 */

import { h, icon, replace } from '../lib/dom'
import { app } from '../lib/app'
import { entryConflictFor, getEntryState } from '../lib/entry'
import { linkColor } from '../lib/link'
import { fmtSpeed } from '../lib/format'
import type { LinkId, Snapshot } from '../lib/types'
import type { View } from './types'

const IC_ALERT =
  '<circle cx="12" cy="12" r="9"/><line x1="12" y1="8" x2="12" y2="13"/><line x1="12" y1="16" x2="12.01" y2="16"/>'

function weightSeg(current: number): HTMLElement {
  // M-10：手动权重此前只写 localStorage、无任何 RPC 下发 Core，属假操作。
  // 在接线 engine.egress.set_weights 之前禁用控件并明确标注"自动权重"，
  // 避免用户以为调权生效。Core 当前用容量探测的自动 SWRR 权重调度。
  const wrap = h('div', { style: { display: 'flex', alignItems: 'center', gap: '6px' } })
  const seg = h('div', { class: 'seg' })
  for (const w of [1, 2, 3]) {
    seg.append(
      h(
        'button',
        {
          class: w === current ? 'on' : '',
          'aria-pressed': w === current ? 'true' : 'false',
          disabled: 'disabled',
          title: '权重当前由 Core 按链路容量自动调度；手动权重尚未接入，暂不可用。',
          style: { opacity: '0.5', cursor: 'not-allowed' },
        },
        `${w}×`,
      ),
    )
  }
  wrap.append(seg, h('span', { class: 'ds', title: 'Core 按实时容量自动分配SWRR权重' }, '自动'))
  return wrap
}


function switchEl(on: boolean, onChange: (v: boolean) => void): HTMLElement {
  // 审查项 20：开关用 role=switch + aria-checked，状态变化同步到辅助技术。
  const sw = h('button', {
    class: `sw${on ? ' on' : ''}`,
    role: 'switch',
    'aria-checked': on ? 'true' : 'false',
    'aria-label': '启用/停用',
  }, h('i'))
  sw.addEventListener('click', (e) => {
    e.stopPropagation()
    const next = !sw.classList.contains('on')
    sw.setAttribute('aria-checked', next ? 'true' : 'false')
    onChange(next)
  })
  return sw
}

export function createSettings(): View {
  const linkRows = h('div', { class: 'panel-body' })
  const linkMeta = h('div', { class: 'meta' })
  // v4.56 R-03：链路勾选下发 Core 失败时，回滚已完成但要让用户看到真实原因，
  // 不再只在控制台 warn。与 TUN 错误提示共用 notice-err 样式。
  const linkApplyNotice = h('div', { class: 'notice-err', role: 'alert' })
  linkApplyNotice.style.display = 'none'

  // 接管阈值真实由浏览器扩展决定（extension/options.html），桌面端无法读取
  // 或改写扩展存储。这里只做只读展示，避免一个"拖了却不生效"的假滑块。
  const thValue = h('div', { class: 'meta' }, '由浏览器扩展设置')
  const thDesc = h(
    'div',
    { class: 'desc-sm' },
    '接管阈值在浏览器扩展选项页设置（默认 100 MiB）。小于阈值由浏览器原生下载；大于阈值由 HyperNet 接管并多链路分块。',
  )

  // 保存位置：真实显示最近一次接管任务的落盘目录（来自 download.list），
  // 而非写死的 D:\Downloads。无任务时提示由浏览器下载目录决定。
  const savePathText = h(
    'span',
    { class: 'path-text', title: '最近一次接管任务的保存目录' },
    '暂无接管任务 · 由浏览器下载目录决定',
  )
  let latestSaveDir = ''
  const copyPathBtn = h(
    'button',
    {
      class: 'btn sm ghost',
      title: '复制保存目录',
      onclick: () => void (async () => {
        if (!latestSaveDir) return
        try {
          await navigator.clipboard.writeText(latestSaveDir)
          copyPathBtn.textContent = '已复制'
          window.setTimeout(() => (copyPathBtn.textContent = '复制'), 1200)
        } catch {
          copyPathBtn.textContent = '复制失败'
          window.setTimeout(() => (copyPathBtn.textContent = '复制'), 1200)
        }
      })(),
    },
    '复制',
  ) as HTMLButtonElement
  copyPathBtn.disabled = true
  const openFolderBtn = h(
    'button',
    {
      class: 'btn sm ghost',
      title: '在文件管理器中打开最近任务的保存目录',
      onclick: () => void (async () => {
        if (!latestSaveDir) return
        try {
          const { invoke } = await import('@tauri-apps/api/core')
          await invoke('reveal_path', { path: latestSaveDir })
        } catch {
          /* 浏览器预览模式无 Tauri，忽略 */
        }
      })(),
    },
    '打开文件夹',
  ) as HTMLButtonElement
  openFolderBtn.disabled = true

  // 主题分段
  const themeSeg = h('div', { class: 'seg' })
  const themeOpts: { id: 'light' | 'dark' | 'system'; label: string }[] = [
    { id: 'light', label: '浅色' },
    { id: 'dark', label: '深色' },
    { id: 'system', label: '系统' },
  ]
  for (const o of themeOpts) {
    themeSeg.append(
      h('button', { class: '', 'aria-pressed': app.theme === o.id ? 'true' : 'false', onclick: () => app.setTheme(o.id) }, o.label),
    )
  }
  function paintTheme(): void {
    const btns = themeSeg.querySelectorAll('button')
    themeOpts.forEach((o, i) => {
      const on = app.theme === o.id
      btns[i].classList.toggle('on', on)
      btns[i].setAttribute('aria-pressed', on ? 'true' : 'false')
    })
  }
  app.onTheme(() => paintTheme())
  paintTheme()

  // 服务状态
  const coreTag = h('span', { class: 'tag ok' }, '运行中')
  // T-15：面板头由真实 Core 状态驱动，Core 未运行时不再写死「健康」。
  const healthTag = h('div', { class: 'meta is-ok' }, '检测中')
  const tunnelTag = h('span', { class: 'tag' }, '已停止')
  const tunnelNote = h('div', { class: 'ds' }, '')
  // 流量入口区的 TUN 开关与「服务与权限」区的启动按钮共用同一真实逻辑，
  // 不再是一个点了没反应的假开关。
  const entryTunnelSw = switchEl(false, () => void toggleTunnel())
  /**
   * v4.65：E1/E2 严格互斥入口锁。
   *
   * 两个开关共用一把 busy 锁，避免「关 E2 → 开 E1」的多步流程被用户连点
   * 打断；互斥对象由各自流程在真正变更前读取，成功后即写入真源：
   * - E1 真源 = localStorage hypernet.sysproxy（getEntryState 读它）
   * - E2 真源 = core.tunnel.running（Core 快照，下一轮 core_probe 回填）
   */
  let entryBusy = false
  let tunnelError = ''

  // ---- E1 系统代理（HTTP/HTTPS，HKCU）----
  const SYS_PROXY_KEY = 'hypernet.sysproxy'
  const SYS_PROXY_PORT_KEY = 'hypernet.sysproxy.port'
  // T-01：记录**实际启用**的端口。关闭路径不再依赖输入框或配置默认值，
  // 用户启用后改输入框也不会留下指向旧端口的 HKCU 代理残留。
  const SYS_PROXY_ENABLED_PORT_KEY = 'hypernet.sysproxy.enabledPort'
  const storedPort = Number(localStorage.getItem(SYS_PROXY_PORT_KEY) || '8080')
  let sysProxyPort =
    Number.isInteger(storedPort) && storedPort >= 1024 && storedPort <= 65535 ? storedPort : 8080
  let sysProxyOn = localStorage.getItem(SYS_PROXY_KEY) === '1'
  const sysProxyPortInput = h('input', {
    class: 'inp-sm',
    type: 'number',
    min: '1024',
    max: '65535',
    value: String(sysProxyPort),
    'aria-label': '系统代理端口',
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
      : '未启用 · HTTP/HTTPS 走直连',
  )
  function setSysProxyStatus(text: string, error = false): void {
    sysProxyStatus.textContent = text
    sysProxyStatus.classList.toggle('is-error', error)
    if (error) sysProxyStatus.setAttribute('role', 'alert')
    else sysProxyStatus.removeAttribute('role')
  }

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
        setSysProxyStatus(sysProxyOn
          ? `已启用 · 127.0.0.1:${sysProxyPort}（HTTP/HTTPS）`
          : '未启用 · HTTP/HTTPS 走直连')
      }
    } catch {
      /* 配置读取失败时保留默认 8080 */
    }
  })()
  const sysProxySw = switchEl(sysProxyOn, () => void toggleSysProxy())
  // 一次性核对系统代理真实状态：HKCU 可能被守卫/外部工具改动，localStorage
  // 只是本工具的意图记录，冲突时以系统真实状态为准。
  void (async () => {
    try {
      const mod = await import('@tauri-apps/api/core')
      const st = await mod.invoke<{ enabled: boolean; server?: string }>('system_proxy_status')
      sysProxyOn = st.enabled
      sysProxySw.classList.toggle('on', st.enabled)
      if (st.enabled) {
        // 以系统真实 ProxyServer 为准回填「实际启用端口」，供关闭/守卫使用。
        const m = /(?:^|[;=\s])127\.0\.0\.1:(\d{2,5})/.exec(st.server || '')
        const actual = m ? Number(m[1]) : sysProxyPort
        if (Number.isInteger(actual) && actual >= 1024 && actual <= 65535) {
          localStorage.setItem(SYS_PROXY_ENABLED_PORT_KEY, String(actual))
        }
      } else {
        localStorage.removeItem(SYS_PROXY_ENABLED_PORT_KEY)
      }
      setSysProxyStatus(st.enabled
        ? `已启用 · ${st.server || `127.0.0.1:${sysProxyPort}`}（HTTP/HTTPS）`
        : '未启用 · HTTP/HTTPS 走直连')
      localStorage.setItem(SYS_PROXY_KEY, st.enabled ? '1' : '0')
    } catch {
      /* 非 Tauri 环境保留 localStorage 意图值 */
    }
  })()

  async function toggleSysProxy(): Promise<void> {
    if (entryBusy) return
    const target = !sysProxyOn
    const port = Number(sysProxyPortInput.value)
    if (!Number.isInteger(port) || port < 1024 || port > 65535) {
      setSysProxyStatus('端口无效（1024-65535）', true)
      sysProxySw.classList.toggle('on', sysProxyOn)
      return
    }
    entryBusy = true
    sysProxySw.classList.toggle('on', target)
    setSysProxyStatus(target ? '正在启用…' : '正在关闭…')
    try {
      const mod = await import('@tauri-apps/api/core')
      // v4.65 严格互斥：开 E1 前必须先停 E2。tunnel.stop 保留代理运行，
      // 所以下面的 proxy_start 走 ensure_proxy 幂等复用/重建，不会冲突。
      const tunnelRunning = app.snapshot.core.tunnel?.running === true
      if (entryConflictFor('proxy', target, tunnelRunning, sysProxyOn) === 'tun') {
        setSysProxyStatus('正在关闭 TUN 数据面…')
        const stopped = await mod.invoke<{ ok: boolean; error?: string }>('tunnel_stop')
        if (stopped && stopped.ok === false && stopped.error) {
          throw new Error(`关闭 E2 失败：${stopped.error}`)
        }
        tunnelError = ''
        entryTunnelSw.classList.remove('on')
      }
      let effectivePort = port
      if (target) {
        // E2 刚被关闭（或本就未开）：独立启动代理并注册系统代理。
        const started = await mod.invoke<{ ok: boolean; error?: string }>('proxy_start', {
          port,
          ifIndices: app.source.enabledIfIndices(),
        })
        if (started && started.ok === false && started.error) {
          throw new Error(started.error)
        }
        effectivePort = port
        await mod.invoke('system_proxy_enable', { port: effectivePort })
        sysProxyPort = effectivePort
        sysProxyPortInput.value = String(effectivePort)
        localStorage.setItem(SYS_PROXY_PORT_KEY, String(effectivePort))
        localStorage.setItem(SYS_PROXY_ENABLED_PORT_KEY, String(effectivePort))
      } else {
        await mod.invoke('system_proxy_disable')
        localStorage.removeItem(SYS_PROXY_ENABLED_PORT_KEY)
      }
      sysProxyOn = target
      localStorage.setItem(SYS_PROXY_KEY, target ? '1' : '0')
      setSysProxyStatus(target
        ? `已启用 · 127.0.0.1:${effectivePort}（HTTP/HTTPS）`
        : '未启用 · HTTP/HTTPS 走直连')
    } catch (e) {
      sysProxySw.classList.toggle('on', sysProxyOn)
      setSysProxyStatus(`切换失败：${e instanceof Error ? e.message : String(e)}`, true)
    } finally {
      entryBusy = false
    }
  }

  async function toggleTunnel(): Promise<void> {
    if (entryBusy) return
    entryBusy = true
    entryTunnelSw.style.opacity = '0.5'
    // TUN 启动失败最常见的原因是 Core 进程（不是 UI）没提权。旧实现把
    // 错误静默吞掉，用户只看到"开关没反应"，无法自行排障。
    tunnelError = ''
    try {
      const mod = await import('@tauri-apps/api/core')
      const running = app.snapshot.core.tunnel?.running === true
      if (entryConflictFor('tun', !running, running, sysProxyOn) === 'proxy') {
        // v4.65 严格互斥：开 E2 前必须先关 E1（还原系统代理 + 停内置代理）。
        // 两步都完成后再启动 TUN，避免两者同时注册出口。
        await mod.invoke('system_proxy_disable')
        const stopped = await mod.invoke<{ ok: boolean; error?: string }>('proxy_stop')
        if (stopped && stopped.ok === false && stopped.error) {
          throw new Error(`关闭 E1 失败：${stopped.error}`)
        }
        sysProxyOn = false
        sysProxySw.classList.remove('on')
        localStorage.setItem(SYS_PROXY_KEY, '0')
        localStorage.removeItem(SYS_PROXY_ENABLED_PORT_KEY)
        setSysProxyStatus('未启用 · HTTP/HTTPS 走直连')
      }
      const cmd = running ? 'tunnel_stop' : 'tunnel_start'
      // 启动时带上用户已启用的链路子集：禁用 LAN 后新建的 TUN/代理池
      // 不再把 LAN 偷偷加回来。stop 不需要参数。
      const rpc: { ok?: boolean; error?: string } = await mod.invoke(
        cmd,
        running ? {} : { ifIndices: app.source.enabledIfIndices() },
      )
      if (rpc && rpc.ok === false && rpc.error) tunnelError = rpc.error
    } catch (e) {
      tunnelError = e instanceof Error ? e.message : String(e)
    }
    entryBusy = false
    entryTunnelSw.style.opacity = ''
    paintTunnelError()
  }

  /** 错误信息用危险色 + 图标 + role=alert，避免三级灰/琥珀色被漏看。 */
  function setTunnelErrorNote(message: string): void {
    if (!message) {
      tunnelNote.replaceChildren()
      tunnelNote.className = 'ds'
      tunnelNote.removeAttribute('role')
      return
    }
    tunnelNote.replaceChildren(icon(IC_ALERT, 13, 1.7), document.createTextNode(message))
    tunnelNote.className = 'notice-err'
    tunnelNote.setAttribute('role', 'alert')
  }
  /** 把 TUN 启动失败原因直接显示在设置页（不 silent 吞错）。 */
  function paintTunnelError(): void {
    tunnelTag.textContent = '启动失败'
    tunnelTag.className = 'tag err'
    tunnelTag.title = tunnelError
    setTunnelErrorNote(tunnelError)
  }
  const pipeTag = h('span', { class: 'tag ok' }, '已连接')
  const runningModeTag = h('span', { class: 'tag' }, '未运行')
  // 审查项 8：面板头显示当前生效入口，与标题栏/状态栏/侧栏读同一真源。
  const entryHint = h('div', { class: 'meta' }, '推荐 E1')
  // 出口池健康行（P1）：每出口 busy/冷却状态，由 tunnel.status 的 egress 快照驱动
  const egressDs = h('div', { class: 'ds' }, '出口池未运行')

  const left = h(
    'div',
    { class: 'col' },
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl-cn' }, '链路管理'), linkMeta),
      linkApplyNotice,
      linkRows,
    ),
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl-cn' }, '下载接管阈值'), thValue),
      h(
        'div',
        { class: 'panel-body' },
        thDesc,
      ),
    ),
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl-cn' }, '下载行为')),
      h(
        'div',
        { class: 'panel-body' },
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '每服务器并发流'), h('div', { class: 'ds' }, '引擎按链路带宽自适应窗口，无需手动指定')),
          h('div', { class: 'rt' }, h('span', { class: 'tag' }, '自适应')),
        ),
        h(
          'div',
          { class: 'field' },
          h('div', { class: 'fl' }, '保存位置'),
          h('div', { class: 'pathline' }, savePathText, copyPathBtn, openFolderBtn),
        ),
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '完成后打开文件夹'), h('div', { class: 'ds' }, '由浏览器下载设置决定，工具不改此行为')),
          h('div', { class: 'rt' }, h('span', { class: 'tag' }, '浏览器管理')),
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
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl-cn' }, '流量入口模式'), entryHint),
      h(
        'div',
        { class: 'panel-body' },
        h(
          'div',
          { class: 'srow', style: { alignItems: 'flex-start' } },
          h(
            'div',
            { style: { flex: '1' } },
            h('div', { class: 'nm', style: { display: 'flex', alignItems: 'center', gap: '8px' } }, '系统代理', h('span', { class: 'tag ok' }, 'E1 推荐')),
            h('div', { class: 'ds', style: { marginTop: '5px', lineHeight: '1.5' }, title: 'WinINET 是 Windows 应用常用的 HTTP/HTTPS 网络库，系统代理模式通过它覆盖浏览器等程序的网页流量。' }, '无需管理员 · 覆盖 WinINET 的 HTTP/HTTPS'),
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
          { class: 'srow', style: { alignItems: 'flex-start' } },
          h(
            'div',
            { style: { flex: '1' } },
            h('div', { class: 'nm', style: { display: 'flex', alignItems: 'center', gap: '8px' } }, '系统级 TUN', h('span', { class: 'tag' }, 'E2'), h('span', { class: 'tag warn' }, '需管理员')),
            h('div', { class: 'ds', style: { marginTop: '5px', lineHeight: '1.5' } }, 'Wintun 虚拟网卡 + 定向路由 · 需提权的 Core 进程（不是只提权界面）'),
          ),
          h('div', { class: 'rt' }, entryTunnelSw),
        ),
        h(
          'div',
          { class: 'srow', style: { alignItems: 'flex-start', opacity: '0.55' } },
          h(
            'div',
            { style: { flex: '1' } },
            h('div', { class: 'nm', style: { display: 'flex', alignItems: 'center', gap: '8px' } }, 'WFP 进程重定向', h('span', { class: 'tag' }, 'E3 · 未实装')),
            h('div', { class: 'ds', style: { marginTop: '5px', lineHeight: '1.5' } }, 'Callout 驱动 · 精确到进程 · 尚未实现，当前由 TUN 全局分流覆盖'),
          ),
          h('div', { class: 'rt' }, h('span', { class: 'tag', title: 'WFP Callout 是 Windows 过滤平台的驱动级回调，可按进程精确分流。该模式尚未实现，未提供开关；当前由 TUN 全局分流覆盖。' }, '规划中')),
        ),
      ),
    ),
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl-cn' }, '服务与权限'), healthTag),
      h(
        'div',
        { class: 'panel-body' },
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, 'HyperNet Core'), h('div', { class: 'ds' }, 'SYSTEM · 自动启动')),
          h('div', { class: 'rt' }, coreTag),
        ),
        h(
          'div',
          { class: 'srow' },
          h(
            'div',
            { class: 'sc' },
            h('div', { class: 'nm' }, '数据面（TUN + 分流）'),
            h('div', { class: 'ds' }, 'tun2socks + Wintun + /1 路由 · 经 Core 托管 · 启停请用上方入口开关'),
            // 错误提示归入左侧文字块，避免占用 .rt 后的 flex 空间导致状态标签无法贴右。
            tunnelNote,
          ),
          // 审查项 15：服务区只做状态/诊断，启停统一由「流量入口模式」的开关负责。
          h('div', { class: 'rt' }, tunnelTag),
        ),
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '出口池健康'), egressDs),
        ),
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '命名管道'), h('div', { class: 'ds', title: 'DACL（自主访问控制列表）限定只有安装用户和 SYSTEM 能连接该管道，防止本机其他程序伪造控制指令。' }, '\\\\.\\pipe\\hypernet-core · DACL 已加固')),
          h('div', { class: 'rt' }, pipeTag),
        ),
        h(
          'div',
          { class: 'srow' },
          h('div', null, h('div', { class: 'nm' }, '开机自启'), h('div', { class: 'ds' }, '服务模式随系统启动；由安装时 --install 决定')),
          h('div', { class: 'rt' }, runningModeTag),
        ),
      ),
    ),
    h(
      'div',
      { class: 'panel' },
      h('div', { class: 'panel-head' }, h('div', { class: 'lbl-cn' }, '外观')),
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

  function update(s: Snapshot): void {
    // 系统代理可能被后台守卫关闭（Core 退出/代理停止），保持开关同步
    let sysOn = localStorage.getItem(SYS_PROXY_KEY) === '1'
    // v4.65 互斥不变式：E2(TUN) 运行时 E1 必须为关。外部（CLI/服务）启动
    // TUN 时 localStorage 可能仍留着 E1=1，这里强制校正真源与开关，
    // 保证 getEntryState 读到的也是唯一生效的入口。
    const tunRunning = s.core.tunnel?.running === true
    if (tunRunning && sysOn) {
      sysOn = false
      localStorage.setItem(SYS_PROXY_KEY, '0')
      localStorage.removeItem(SYS_PROXY_ENABLED_PORT_KEY)
    }
    if (sysOn !== sysProxyOn) {
      sysProxyOn = sysOn
      sysProxySw.classList.toggle('on', sysOn)
      setSysProxyStatus(sysOn
        ? `已启用 · 127.0.0.1:${sysProxyPort}（HTTP/HTTPS）`
        : '未启用 · HTTP/HTTPS 走直连')
    }
    const entry = getEntryState(s)
    entryHint.textContent = entry.active
      ? `当前生效 · ${entry.badge}`
      : '推荐 E1 · 系统代理'
    entryHint.className = entry.active ? 'meta is-ok' : 'meta'

    linkMeta.textContent = `${s.links.length} 张网卡`
    if (s.linkApplyError) {
      linkApplyNotice.textContent = `链路选择下发失败，开关已回滚：${s.linkApplyError}`
      linkApplyNotice.style.display = ''
    } else {
      linkApplyNotice.style.display = 'none'
    }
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
            weightSeg(l.weight),
            switchEl(l.enabled, (on: boolean) => app.source.setLinkEnabled(l.id as LinkId, on)),
          ),
        ),
      ),
    )

    coreTag.textContent = s.core.running ? '运行中' : '未运行'
    coreTag.className = s.core.running ? 'tag ok' : 'tag'
    healthTag.textContent = s.core.running ? '健康' : '未连接'
    healthTag.className = s.core.running ? 'meta is-ok' : 'meta is-error'
    // 开机自启：如实反映 Core 运行模式，不提供假的开关。
    const isService = s.core.mode === 'service'
    runningModeTag.textContent = !s.core.running ? '未运行' : isService ? '服务模式 · 开机自启' : '控制台 · 手动启动'
    runningModeTag.className = isService ? 'tag ok' : 'tag'
    runningModeTag.title = isService
      ? 'Core 已安装为 Windows 服务，随系统启动'
      : 'Core 当前为控制台模式；执行 hypernet-core.exe --install 安装为服务后可开机自启'
    // 数据面状态（真实探测回填）
    const t = s.core.tunnel
    const tRunning = t?.running === true
    tunnelTag.textContent = tRunning
      ? `运行中 · IfIndex ${t?.if_index}`
      : t?.error
        ? '错误'
        : '已停止'
    tunnelTag.className = tRunning ? 'tag ok' : t?.error || tunnelError ? 'tag err' : 'tag'
    tunnelTag.title = tRunning === false && t?.error ? t.error : tunnelError
    // Core 侧探测到的错误同样要可见；本地操作错误优先，避免互相覆盖。
    setTunnelErrorNote(tunnelError || t?.error || '')
    // 流量入口区的 TUN 开关与数据面真实状态同步
    entryTunnelSw.classList.toggle('on', tRunning)
    // 保存位置：从最近一次接管任务的真实落盘路径回填
    const latestDl = [...s.tasks]
      .filter((t) => t.kind === 'download' && !!t.savePath && t.savePath !== 'HyperNet 接管下载')
      .sort((a, b) => (a.kind === 'download' && b.kind === 'download' ? b.doneBytes - a.doneBytes : 0))[0]
    if (latestDl && latestDl.kind === 'download') {
      // datasource 已把 Core 的最终文件路径收敛为目录，这里直接展示，不再二次截断。
      latestSaveDir = latestDl.savePath
      savePathText.textContent = latestSaveDir
      savePathText.title = latestSaveDir
      copyPathBtn.disabled = false
      openFolderBtn.disabled = false
    } else {
      latestSaveDir = ''
      savePathText.textContent = '暂无接管任务 · 由浏览器下载目录决定'
      savePathText.title = ''
      copyPathBtn.disabled = true
      openFolderBtn.disabled = true
    }
    pipeTag.textContent = s.core.running ? '已连接' : '断开'
    pipeTag.className = s.core.running ? 'tag ok' : 'tag'
    // 出口池健康（真实快照回填）：TUN 未运行时，内置代理也可能正在为
    // 接管下载维护出口池，必须回退到 proxy.egress 才不会误报"未运行"。
    const eg = t?.egress ?? s.core.proxy?.egress
    if (eg && eg.length > 0) {
      egressDs.textContent = eg
        .map((e) => {
          const rate = fmtSpeed((e.bytes_per_sec ?? 0) / (1024 * 1024))
          // v4.66：上下行累计（UDP 已精确分向；TCP relay 计入下行）
          const io = e.upload_bytes || e.download_bytes
            ? ` · ↑${fmtSpeed((e.upload_bytes ?? 0) / 1024 / 1024)} ↓${fmtSpeed((e.download_bytes ?? 0) / 1024 / 1024)}`
            : ''
          // v4.67：仅在有实测样本时显示 RTT，避免把无样本的 0ms 当成实测值。
          const q = (e.confidence ?? 0) > 0 && (e.rtt_ms ?? 0) > 0
            ? ` · RTT ${Math.round(e.rtt_ms ?? 0)}ms`
            : ''
          const base = `${e.name}(${e.if_index}) 活跃 ${e.busy} · ${rate}${io}${q}`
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
