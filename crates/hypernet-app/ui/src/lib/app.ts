/**
 * 应用级状态：当前视图、主题、数据快照分发。
 *
 * 视图只订阅、不持有全局状态，便于后续把 MockSource 换成 IpcSource 而不动视图。
 */

import { createDataSource, type CoreStatusProbe, type DataSource } from './datasource'
import type { Link, Snapshot } from './types'

export type ViewId = 'p1' | 'p2' | 'p3' | 'p4' | 'p5'
export type ThemeMode = 'light' | 'dark' | 'system'

const THEME_KEY = 'hypernet.theme'
const VALID_VIEWS: ViewId[] = ['p1', 'p2', 'p3', 'p4', 'p5']

type SnapshotListener = (s: Snapshot) => void
type ViewListener = (v: ViewId) => void
type ThemeListener = (t: ThemeMode, resolved: 'light' | 'dark') => void

class AppState {
  private _source: DataSource | null = null
  private _snapshot: Snapshot | null = null
  private _view: ViewId = 'p1'
  /** 从总览任务卡跳转时携带的目标任务 ID，供目标视图一次性选中。 */
  private _focusTaskId: string | null = null
  private _theme: ThemeMode = 'dark'
  private _resolved: 'light' | 'dark' = 'dark'

  private snapListeners = new Set<SnapshotListener>()
  private viewListeners = new Set<ViewListener>()
  private themeListeners = new Set<ThemeListener>()

  private media: MediaQueryList = window.matchMedia('(prefers-color-scheme: dark)')
  private coreTimer = 0
  /** N-14：连续探测失败计数，达到阈值才还原系统代理，避免单次抖动误关。 */
  private proxyFailStreak = 0

  get source(): DataSource {
    if (!this._source) throw new Error('AppState 未初始化')
    return this._source
  }

  get snapshot(): Snapshot {
    if (!this._snapshot) throw new Error('AppState 未初始化')
    return this._snapshot
  }

  get view(): ViewId {
    return this._view
  }

  /**
   * 当前选中的任务（详情视图跟随）。
   *
   * 旧实现是「一次性消费」：详情视图每秒重算，第二次 `takeFocusTask()` 就
   * 返回 null 并回退到 `downloads[0]`——表现为「点第二个任务，1 秒后显示
   * 第一个」。现在改为**持久选中**：只有用户主动选其它任务、或该任务从
   * 列表消失时才会改变。
   */
  setFocusTask(id: string | null): void {
    this._focusTaskId = id
  }

  /** 详情视图读取当前选中任务（不清除）。 */
  get focusedTaskId(): string | null {
    return this._focusTaskId
  }

  get theme(): ThemeMode {
    return this._theme
  }

  get resolvedTheme(): 'light' | 'dark' {
    return this._resolved
  }

  init(links: Link[], coreAvailable = true, tauri = false): void {
    this._source = createDataSource(links, coreAvailable, tauri)
    this._snapshot = this._source.snapshot()

    this._source.subscribe((s) => {
      this._snapshot = s
      for (const fn of this.snapListeners) fn(s)
    })

    this.initTheme()
    this.initView()
  }

  /**
   * 启动 Core 状态轮询。探测函数由调用方注入（Tauri 用 invoke，浏览器可用桩），
   * 这样 AppState 不直接依赖 Tauri API。
   */
  startCorePolling(probe: () => Promise<CoreStatusProbe>, intervalMs = 5000): void {
    // N-21：单飞 + 代次。Core 响应慢于轮询周期时，旧响应可能在新响应之后
    // 才返回并覆盖新状态；这里跳过重叠轮询，并用代次丢弃过期结果。
    let inFlight = false
    let generation = 0
    let applied = 0
    const tick = async (): Promise<void> => {
      if (inFlight) return
      inFlight = true
      const myGen = ++generation
      let result: CoreStatusProbe
      try {
        result = await probe()
      } catch (e) {
        result = {
          running: false,
          error: e instanceof Error ? e.message : String(e),
        }
      } finally {
        inFlight = false
      }
      // 只应用最新一代结果；旧响应直接丢弃，避免倒序覆盖。
      if (myGen < applied) return
      applied = myGen
      this.source.applyCoreStatus(result)
      await this.guardSystemProxy(result)
    }
    void tick()
    this.coreTimer = window.setInterval(() => void tick(), intervalMs)
  }

  /**
   * 系统代理守卫：Core 退出或内置代理停止时，自动还原 HKCU 系统代理，
   * 避免应用继续把 HTTPS 发往一个已关闭的 127.0.0.1 端口。
   */
  private async guardSystemProxy(result: CoreStatusProbe): Promise<void> {
    if (localStorage.getItem('hypernet.sysproxy') !== '1') {
      // T-22：用户关闭代理时清零连续失败计数，否则「失败 2 次 → 关 → 再开」
      // 会在第 3 次探测时立即还原，少于约定的 3 次连续失败。
      this.proxyFailStreak = 0
      localStorage.removeItem('hypernet.sysproxy.enabledPort')
      return
    }
    const proxyAlive = !!(result.running && result.tunnel && result.tunnel.proxy_port)
    if (proxyAlive) {
      this.proxyFailStreak = 0
      return
    }
    // N-14：单次探测失败（Core 抖动、一次 RPC 超时）不足以判定代理已死。
    // 连续 3 次（约 3 秒）才还原，避免误关用户正在使用的代理。
    this.proxyFailStreak += 1
    if (this.proxyFailStreak < 3) return
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      await invoke('system_proxy_disable')
      await invoke('proxy_stop')
    } catch {
      /* 尽力还原；Core 不可达时 stop 会失败，忽略 */
    }
    localStorage.setItem('hypernet.sysproxy', '0')
    localStorage.removeItem('hypernet.sysproxy.enabledPort')
    this.proxyFailStreak = 0
  }

  stopCorePolling(): void {
    if (this.coreTimer) {
      window.clearInterval(this.coreTimer)
      this.coreTimer = 0
    }
  }

  onSnapshot(fn: SnapshotListener): void {
    this.snapListeners.add(fn)
    if (this._snapshot) fn(this._snapshot)
  }

  onView(fn: ViewListener): void {
    this.viewListeners.add(fn)
    fn(this._view)
  }

  onTheme(fn: ThemeListener): void {
    this.themeListeners.add(fn)
    fn(this._theme, this._resolved)
  }

  setView(v: ViewId): void {
    if (v === this._view) return
    this._view = v
    if (history.replaceState) history.replaceState(null, '', `#${v}`)
    for (const fn of this.viewListeners) fn(v)
  }

  /* ---------------- 主题 ---------------- */

  private initTheme(): void {
    // 调试/截图便利：?theme=light|dark|system 可强制指定，优先级高于本地存储
    const forced = new URLSearchParams(location.search).get('theme') as ThemeMode | null
    const stored = localStorage.getItem(THEME_KEY) as ThemeMode | null
    const initial =
      forced === 'light' || forced === 'dark' || forced === 'system'
        ? forced
        : stored === 'light' || stored === 'dark' || stored === 'system'
          ? stored
          : 'dark'
    this.setTheme(initial, false)

    this.media.addEventListener('change', () => {
      if (this._theme === 'system') this.applyTheme()
    })
  }

  setTheme(mode: ThemeMode, persist = true): void {
    this._theme = mode
    if (persist) localStorage.setItem(THEME_KEY, mode)
    this.applyTheme()
  }

  /** 在 light / dark 之间快速切换（标题栏按钮）。 */
  toggleTheme(): void {
    const next: ThemeMode = this._resolved === 'dark' ? 'light' : 'dark'
    this.setTheme(next)
  }

  private applyTheme(): void {
    const resolved: 'light' | 'dark' =
      this._theme === 'system' ? (this.media.matches ? 'dark' : 'light') : this._theme
    this._resolved = resolved
    document.documentElement.dataset.theme = resolved
    for (const fn of this.themeListeners) fn(this._theme, resolved)
  }

  private initView(): void {
    const h = location.hash.replace('#', '') as ViewId
    if (VALID_VIEWS.includes(h)) this._view = h
    for (const fn of this.viewListeners) fn(this._view)
  }
}

export const app = new AppState()
