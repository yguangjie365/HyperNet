/**
 * 数据源抽象。
 *
 * UI 只依赖 `DataSource` 接口，不关心数据来自哪里：
 * - 当前：`MockSource` —— 真实网卡信息（Tauri `list_adapters`）+ 模拟的实时速率/任务进度
 * - 后续：`IpcSource` —— 通过命名管道从 Core 服务取真实数据（P0-1 完成后替换）
 *
 * 这样做的好处是 UI 层不会被 Core 的落地进度阻塞，且替换时不需要改任何视图代码。
 */

import type {
  AppRule,
  AppTask,
  Chunk,
  DownloadStatus,
  DownloadTask,
  Link,
  LinkId,
  LinkShare,
  Snapshot,
  StreamRow,
} from './types'
import { extBadge } from './format'

export interface DataSource {
  snapshot(): Snapshot
  subscribe(fn: (s: Snapshot) => void): () => void
  dispose(): void

  setLinkEnabled(id: LinkId, on: boolean): void
  setLinkWeight(id: LinkId, w: number): void
  /** 当前启用链路的 IfIndex（供 tunnel/proxy 启动时下发 Core）。 */
  enabledIfIndices(): number[]
  pauseDownload(id: string): void
  resumeDownload(id: string): void
  cancelDownload(id: string): void
  /** 清除所有终态（已完成/失败/取消）接管任务。 */
  clearCompletedDownloads(): void
  /** 清除单条终态任务（v4.81）。活跃任务应使用 cancelDownload。 */
  clearDownload(id: string): void

  /** Core 探测结果回填（由 Tauri 侧 core_probe 驱动）。 */
  applyCoreStatus(probe: CoreStatusProbe): void
  /** Native Messaging 桥接注册状态回填（由 Tauri 侧 bridge_status 驱动）。 */
  applyBridgeStatus(status: BridgeStatus): void
}

/** 与 Rust 侧 `BridgeStatus` 字段对齐。 */
export interface BridgeStatus {
  chrome_registered: boolean
  edge_registered: boolean
  origin_configured: boolean
  /** 命令/查询本身失败时为 true；此时三个布尔值不代表「未注册」。 */
  probe_failed?: boolean
  probe_error?: string
}

/** 与 Rust 侧 `CoreProbe` 字段对齐（snake_case 由 serde 输出）。 */
export interface CoreStatusProbe {
  running: boolean
  status?: {
    protocol: number
    server_version: string
    mode: string
    uptime_seconds: number
    sessions: number
    requests_handled: number
    adapters: number
  }
  /** TunnelStatusResult（snake_case 原样透传），Core 未启动数据面时为 null。 */
  tunnel?: {
    running: boolean
    tun_name: string
    if_index: number | null
    tun2socks_pid: number | null
    proxy_port: number | null
    error: string | null
    /** 出口池健康快照（原样透传，Core 内置代理运行时才有值） */
    egress?:
      | {
          if_index: number
          name: string
          ipv4: string | null
          busy: number
          consec_fail: number
          cooling: boolean
          cooldown_left_ms: number
          /** 窗口吞吐（字节/秒），Core v4.23+ 提供；旧 Core 缺字段按 0 处理 */
          bytes_per_sec?: number
        }[]
      | null
  } | null
  /** engine.proxy.status：链路开关会自动准备内置代理，入口状态必须读它。 */
  proxy?: {
    running: boolean
    port: number | null
    egress?:
      | {
          if_index: number
          name: string
          ipv4: string | null
          busy: number
          consec_fail: number
          cooling: boolean
          cooldown_left_ms: number
          bytes_per_sec?: number
        }[]
      | null
  } | null
  /** 真实接管任务列表（download.list），驱动任务卡。 */
  downloads?: {
    task_id: string
    state: 'pending' | 'running' | 'completed' | 'canceled' | 'failed'
    downloaded: number
    total: number | null
    speed_bps: number
    path: string | null
    error: string | null
    filename: string
    url: string
    egress: string[]
    /** 每出口已交付字节 [[ip, bytes]]，聚合加速证据。 */
    per_egress_bytes: [string, number][]
    /** 整体峰值速率（B/s）。完成后 speed_bps 归零，靠它回看表现。 */
    peak_speed_bps?: number
    /** 整体平均速率（B/s）。 */
    avg_speed_bps?: number
    /** 每出口性能明细（峰值/平均）。旧 Core 无此字段。 */
    per_egress_perf?: { ip: string; bytes: number; peak_bps: number; avg_bps: number }[]
    chunks_total: number
    chunks_done: number
    /** 任务开始时刻（Unix 秒）。旧 Core 无此字段。 */
    started_at?: number
  }[]
  /** download.list 因 64 KiB 帧预算被裁剪/摘要化时为 true。 */
  downloads_truncated?: boolean
  /**
   * 进程级连接与经代理吞吐（app.stats）。`proxied > 0` 才是真的被加速；
   * `connections > 0 && proxied === 0` 说明该进程在直连。
   */
  apps?: {
    proxy_port: number
    proxy_running: boolean
    apps: {
      pid: number
      exe: string
      connections: number
      proxied: number
      proxied_bytes: number
      bytes_per_sec: number
    }[]
  } | null
  error?: string
}

const MB = 1024 * 1024
const GB = 1024 * MB

/**
 * 链路 slot/启用态的本地持久化。
 *
 * 三个历史问题都在这里收敛：
 * 1) 链路 id 按枚举顺序分配，LAN 拔掉后 WLAN 顶到 slot a，颜色被误认为 LAN；
 * 2) 用户在设置页禁用 LAN 只改内存，重枚举或重启后又全部启用；
 * 3) 旧版以 IPv4 为主键，手机热点重连换 IP 后偏好失配（v4.52 修复）。
 *
 * 主键优先级：网卡 GUID（跨 DHCP 续租/热点重连稳定）> ifIndex+name。
 * 绝不再用 IPv4 作主键。旧 `ip:` 记录由 migrateLinkPrefs 一次性迁移。
 */
const LINK_PREFS_KEY = 'hypernet.link.prefs.v1'
interface LinkPref {
  id: LinkId
  enabled: boolean
  weight: number
}
type LinkPrefs = Record<string, LinkPref>

function linkPrefKey(l: Pick<Link, 'guid' | 'ifIndex' | 'name'>): string {
  return l.guid ? `guid:${l.guid.toLowerCase()}` : `if:${l.ifIndex}:${l.name}`
}

function loadLinkPrefs(): LinkPrefs {
  try {
    const raw = localStorage.getItem(LINK_PREFS_KEY)
    if (!raw) return {}
    const parsed = JSON.parse(raw) as LinkPrefs
    return parsed && typeof parsed === 'object' ? parsed : {}
  } catch {
    return {}
  }
}

function saveLinkPrefs(prefs: LinkPrefs): void {
  try {
    localStorage.setItem(LINK_PREFS_KEY, JSON.stringify(prefs))
  } catch {
    /* 隐私模式或存储配额不足：退化为会话内有效，不阻断下载 */
  }
}

function persistLinkPrefs(links: Link[]): void {
  const prefs = loadLinkPrefs()
  for (const l of links) {
    if (!l.ipv4 && l.ifIndex <= 0) continue
    prefs[linkPrefKey(l)] = { id: l.id, enabled: l.enabled, weight: l.weight }
  }
  saveLinkPrefs(prefs)
}

/**
 * 合并重枚举结果（用户反馈：连接手机热点后 UI 看不到新网卡）。
 *
 * UI 原先只在启动时枚举一次网卡——连接热点发生在启动之后，界面就永远
 * 看不到。合并规则：同 ifIndex 继承链路 id 与用户态（enabled/weight/累计
 * 流量/速率），实时字段（名称/IP/描述/Up）以最新枚举为准；新网卡分配
 * 空闲 slot（a/b/c），消失的网卡自然移除。
 */
function mergeLinks(old: Link[], fresh: Link[]): Link[] {
  const out: Link[] = []
  const usedIds = new Set<LinkId>()
  for (const f of fresh) {
    // v4.52：优先按 GUID 匹配同一物理网卡，热点重连 ifIndex/IP 变化也不换 slot；
    // 旧版没有 GUID 时回退 ifIndex。
    const prev = old.find((o) =>
      f.guid && o.guid ? o.guid.toLowerCase() === f.guid.toLowerCase() : o.ifIndex === f.ifIndex,
    )
    if (prev && !usedIds.has(prev.id)) {
      usedIds.add(prev.id)
      out.push({
        ...f,
        id: prev.id,
        enabled: prev.enabled,
        weight: prev.weight,
        totalBytes: prev.totalBytes,
        speed: prev.speed,
        latencyMs: prev.latencyMs,
        lossPct: prev.lossPct,
      })
    } else {
      out.push({ ...f, id: '' as LinkId }) // 占位，第二遍分配 slot
    }
  }
  const free = (['a', 'b', 'c'] as LinkId[]).filter((s) => !usedIds.has(s))
  let i = 0
  for (const l of out) {
    if ((l.id as string) === '') {
      l.id = free[i] ?? 'c'
      usedIds.add(l.id)
      i++
    }
  }
  return out
}

/** 演示/降级用的两条链路（真实网卡不可用时）。 */
export function demoLinks(): Link[] {
  return [
    {
      id: 'a',
      name: 'WLAN',
      kind: 'WIFI',
      ifIndex: 11,
      guid: '{demo-a1b2c3d4-0000-0000-0000-00000000000a}',
      ipv4: '192.168.1.2',
      mtu: 1500,
      description: 'Intel AX211',
      up: true,
      enabled: true,
      speed: 12.6,
      latencyMs: 12,
      lossPct: 0,
      totalBytes: 4.2 * GB,
      weight: 1,
    },
    {
      id: 'b',
      name: '手机热点',
      kind: 'USB',
      ifIndex: 14,
      guid: '{demo-b2c3d4e5-0000-0000-0000-00000000000b}',
      ipv4: '10.44.148.209',
      mtu: 1500,
      description: 'iPhone USB',
      up: true,
      enabled: true,
      speed: 15.3,
      latencyMs: 67,
      lossPct: 0.3,
      totalBytes: 4.9 * GB,
      weight: 1,
    },
  ]
}

const RULES: AppRule[] = [
  { exe: 'steam.exe', label: 'Steam', strategy: '加权轮询 1:1', connections: 24, enabled: true, link: 'a' },
  { exe: 'wegame.exe', label: 'WeGame', strategy: '加权轮询 1:1', connections: 12, enabled: true, link: 'b' },
]

function clamp(v: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, v))
}

/** 每条链路的稳态基准速率（MB/s），按类型区分。 */
function baseSpeed(kind: Link['kind']): number {
  if (kind === 'WIFI') return 12.5
  if (kind === 'USB') return 15.5
  if (kind === 'ETH') return 26
  return 8
}

/**
 * 把 Core 上报的真实接管任务转成 UI 的 DownloadTask。
 *
 * 聚合证据：per_egress_bytes 是「每出口源 IP 已交付字节」。按出口 IP 匹配
 * 链路（ipv4 相等）映射到 LinkId；匹配不到的出口用 `other` 中性展示，
 * 绝不借用某条链路的 accent 冒充——这是实机观测而非演示数据。
 */
function realDownloadTask(
  t: NonNullable<CoreStatusProbe['downloads']>[number],
  links: Link[],
): DownloadTask {
  const stateToStatus: Record<string, DownloadStatus> = {
    pending: 'active',
    running: 'active',
    completed: 'complete',
    canceled: 'error',
    failed: 'error',
  }
  const totalBytes = t.total ?? 0
  // 已完成任务以 total 为准：降级单流时引擎的 downloaded 只在完成时置为 total，
  // 且 chunks_done 可能小于 chunks_total，照搬会让用户误以为没下完。
  const doneBytes = t.state === 'completed' ? totalBytes : t.downloaded
  const speed = t.speed_bps / (1024 * 1024)

  // 每出口字节 → LinkShare（按 IP 匹配链路）。
  // 旧 Core 的单流降级任务只上报 egress，不写 per_egress_bytes；此时按出口
  // 数均摊总字节作为估算，并用 estimated 标记，避免下载页整块空白又不冒充
  // 实测证据。单出口场景（最常见）均摊即精确值。
  const measured = t.per_egress_bytes
  // 每出口性能明细按 IP 建索引，供 shares 填充峰值/平均。
  const perfByIp = new Map((t.per_egress_perf ?? []).map((p) => [p.ip, p]))
  // 空出口 IP 是 Core 在"数据面未启动、只能直连"时写入的占位键，
  // 不代表链路贡献；必须标记为直连，否则 UI 会显示"未归属"并把
  // 直连字节算进今日加速。
  // M-02：direct 判定与 egress 列表解耦——只要 per_egress_bytes 的键全为空串
  // 就是直连（新 Core 单流兜底回写 egress=[]、键=''；旧 Core 单流降级只写
  // 空键而 egress 仍为初始列表）。两种都是直连，不能算进加速统计。
  // 仅当完全没有 measured 数据时才依赖 egress 是否为空判断。
  const direct =
    (measured.length > 0 && measured.every(([ip]) => ip.trim().length === 0)) ||
    (t.egress.length === 0 && measured.length === 0)
  const estimated = !direct && measured.length === 0 && t.egress.length > 0
  const entries: [string, number][] = direct
    ? measured.length > 0
      ? measured
      : [['', doneBytes]]
    : estimated
      ? t.egress.map((ip, i) => [
          ip,
          i === 0 ? doneBytes - Math.floor(doneBytes / t.egress.length) * (t.egress.length - 1) : Math.floor(doneBytes / t.egress.length),
        ])
      : measured
  const shares: LinkShare[] = entries.map(([ip, bytes]) => {
    const link = links.find((l) => l.ipv4 === ip)
    const shareSpeed = t.speed_bps > 0 && doneBytes > 0
      ? (bytes / doneBytes) * speed
      : 0
    // 峰值/平均由 Core 记录（任务完成后 speed 归零，这两项才有参考价值）。
    // 旧 Core 无 per_egress_perf 时留 0，UI 以 "—" 显示而不是编造数值。
    const perf = perfByIp.get(ip)
    return {
      id: link?.id ?? ('other' as LinkId),
      bytes,
      speed: shareSpeed,
      peakSpeed: perf ? perf.peak_bps / (1024 * 1024) : 0,
      avgSpeed: perf ? perf.avg_bps / (1024 * 1024) : 0,
      // 引擎未逐个上报连接数；按块数均摊作近似展示。
      streams: t.chunks_total > 0 ? Math.max(1, Math.round(t.chunks_total / Math.max(1, entries.length))) : 1,
      estimated,
    }
  })

  // 分块状态：已完成任务文件已完整，所有块一律显示 done。降级单流时引擎的
  // chunks_done 可能小于 chunks_total（单流不按块推进），若照搬会出现
  // "已完成却有一截灰块"的误导。
  const chunks: Chunk[] = Array.from({ length: t.chunks_total }, (_, i) => {
    const n = i + 1
    const status: Chunk['status'] =
      t.state === 'completed' || n <= t.chunks_done
        ? 'done'
        : t.state === 'running' || t.state === 'pending'
          ? 'active'
          : 'pending'
    const sh = shares[i % Math.max(1, shares.length)]
    return { n, status, link: sh?.id ?? null }
  })

  const streams: StreamRow[] = shares.map((sh, idx) => ({
    id: idx + 1,
    link: sh.id,
    chunk: idx + 1,
    rangeStart: 0,
    speed: sh.speed,
  }))

  const name = t.filename || (t.url.split('/').pop()?.split('?')[0] || t.task_id)
  const savePath = t.path
    ? t.path.replace(/[\\/][^\\/]+$/, '')
    : 'HyperNet 接管下载'

  return {
    kind: 'download',
    id: t.task_id,
    name,
    ext: extBadge(name),
    totalBytes,
    doneBytes,
    speed,
    status: stateToStatus[t.state] ?? 'active',
    startedAt: t.started_at ?? 0,
    savePath,
    // T-13：引擎虽支持跨会话续传，但当前 UI 没有对应的续传/暂停操作，
    // Core 也无 download.pause/resume RPC。如实显示 false，不承诺「可续传」。
    resumable: false,
    fromCore: true,
    // N-20：把 Core 的失败原因带到 UI，否则 failed 只能显示成一个空错误态。
    error: t.error ?? undefined,
    // 峰值/平均：任务完成后 speed 归零，这两项用于回看加速效果。
    peakSpeed: (t.peak_speed_bps ?? 0) / (1024 * 1024),
    avgSpeed: (t.avg_speed_bps ?? 0) / (1024 * 1024),
    direct,
    shares,
    chunks,
    streams,
  }
}

function buildChunks(ratio: number, total: number, links: LinkId[]): Chunk[] {
  const out: Chunk[] = []
  for (let n = 1; n <= total; n++) {
    const at = n / total
    if (at <= ratio - 0.14) out.push({ n, status: 'done', link: links[n % links.length] ?? null })
    else if (at <= ratio + 0.02) out.push({ n, status: 'active', link: links[(n + 1) % links.length] ?? null })
    else out.push({ n, status: 'pending', link: null })
  }
  return out
}

function buildStreams(dl: DownloadTask): StreamRow[] {
  const rows: StreamRow[] = []
  let id = 1
  for (const sh of dl.shares) {
    for (let i = 0; i < sh.streams; i++) {
      rows.push({
        id,
        link: sh.id,
        chunk: 3 + id * 2,
        rangeStart: 0,
        speed: sh.speed / Math.max(1, sh.streams),
      })
      id++
    }
  }
  return rows
}

class MockSource implements DataSource {
  private state: Snapshot
  private timer = 0
  private listeners = new Set<(s: Snapshot) => void>()
  private download: DownloadTask
  private elapsed = 0
  /** 网卡重枚举节流：每 5s 一次（tick 1s × 5） */
  private refreshCountdown = 5
  /** 防止上一次异步枚举未完成时重复触发 */
  private refreshing = false
  /** 当前是否运行在 Tauri 环境（浏览器预览不重枚举） */
  private tauri: boolean
  /** Core 出口吞吐已接入：接入后停止模拟链路速率，避免覆盖真实值 */
  private liveEgress = false
  /** 已用真实接管任务替换演示下载卡；此后 tick 不再推进演示进度 */
  private liveDownloads = false
  /**
   * HN-03：链路下发版本号。连续快速切换时只允许最新一次请求的结果
   * （成功或失败回滚）落到 UI，避免旧请求失败时用旧快照覆盖新选择。
   */
  private linkApplyRev = 0
  /**
   * 用户已主动取消的任务 ID。Core 的 download.list 会保留已取消任务
   * （state=canceled），若不过滤，下一秒 core_probe 就会把它拉回并映射成
   * error 卡——表现为"取消后又被重新添加、不断重试"。此集合与 Core 侧
   * download.cancel RPC 双管齐下：RPC 真正停止下载，集合防止 UI 复活。
   *
   * 两点防护（复审 N-10）：
   * 1) 有界：按插入顺序淘汰，最多保留 `CANCELLED_ID_CAP` 条，避免长会话内存增长；
   * 2) 代次：Core 重启后任务 ID 会从 `dl-1` 重新分配，若沿用旧集合会永久误过滤
   *    新任务。`lastCoreUptime` 记录上次观测的 uptime，发现变小即判定重启并清空。
   */
  private cancelledIds = new Set<string>()
  /** 上一次 core_probe 观测到的 Core 运行秒数，用于检测重启（uptime 回退）。 */
  private lastCoreUptime = -1
  /** 取消集合上限：仅用于防止本会话内已取消任务复活，无需无限增长。 */
  private static readonly CANCELLED_ID_CAP = 200

  constructor(links: Link[], coreAvailable: boolean, tauri = false) {
    const chunks = buildChunks(0.58, 14, ['a', 'b'])

    this.download = {
      kind: 'download',
      id: 'dl-1',
      name: 'ubuntu-24.04.2-desktop-amd64.iso',
      ext: extBadge('ubuntu-24.04.2-desktop-amd64.iso'),
      totalBytes: 6.2 * GB,
      doneBytes: 6.2 * GB * 0.58,
      speed: 18.6,
      status: 'active',
      savePath: 'D:\\Downloads',
      resumable: true,
      // 演示任务也给出峰值/平均，保证预览与真实客户端的信息布局一致。
      peakSpeed: 21.4,
      avgSpeed: 18.1,
      shares: [
        { id: 'a', bytes: 2.9 * GB, speed: 8.7, streams: 4, peakSpeed: 9.4, avgSpeed: 8.2 },
        { id: 'b', bytes: 3.3 * GB, speed: 9.9, streams: 4, peakSpeed: 10.6, avgSpeed: 9.1 },
      ],
      chunks,
      streams: [],
    }
    this.download.streams = buildStreams(this.download)

    const apps: AppTask[] = [
      {
        kind: 'app',
        id: 'app-steam',
        app: 'steam',
        name: 'Steam',
        exe: 'steam.exe',
        running: true,
        connections: 24,
        speed: 9.3,
        rules: 6,
      },
      {
        kind: 'app',
        id: 'app-wegame',
        app: 'wegame',
        name: 'WeGame',
        exe: 'wegame.exe',
        running: true,
        connections: 12,
        speed: 3.1,
        rules: 3,
      },
    ]

    // 真实客户端（Tauri）不使用任何演示基数：Core 未启动代理时聚合速率必须为 0，
    // 否则会凭空显示 41 MB/s，让用户误以为聚合已生效。浏览器预览保留演示数据。
    const demo = !tauri
    if (tauri) {
      for (const l of links) l.speed = 0
      // 应用卡在首帧不能带演示数字：进程是否在跑由 app.stats 决定。
      for (const a of apps) {
        a.running = false
        a.connections = 0
        a.speed = 0
        a.rules = 0
      }
    }
    const enabled = links.filter((l) => l.enabled && l.up)
    const total = enabled.reduce((s, l) => s + l.speed, 0)

    this.tauri = tauri
    // N-13：Tauri 模式下 Core 首探成功前不显示演示下载卡。
    if (tauri) this.liveDownloads = true
    this.state = {
      links,
      // 应用加速卡在真实客户端也保留：数据来自 Core 的 app.stats（真实进程
      // 连接/速率），进程不在时显示"未运行"，不再是演示数据。
      tasks: tauri ? [...apps] : [this.download, ...apps],
      // 真实客户端的连接数必须来自 app.stats，不能用演示常量（24/12）。
      rules: RULES.map((r) => ({ ...r, connections: demo ? r.connections : 0 })),
      totalSpeed: total,
      avgSpeed: demo ? 31.4 : 0,
      peakSpeed: demo ? 39.4 : 0,
      history: {
        a: demo ? Array.from({ length: 60 }, () => 9 + Math.random() * 6) : new Array(60).fill(0),
        total: demo ? Array.from({ length: 60 }, () => 22 + Math.random() * 10) : new Array(60).fill(0),
      },
      todayBytes: demo ? 12.4 * GB : 0,
      savedSeconds: demo ? 504 : 0,
      completedTasks: demo ? 6 : 0,
      downloadsTruncated: false,
      linkApplyError: null,
      todayAppBytes: demo ? 8.6 * GB : 0,
      appConnections: demo ? 36 : 0,
      rulesHit: demo ? 9 : 0,
      accelSeconds: demo ? 8040 : 0,
      core: {
        running: coreAvailable,
        mode: 'unknown',
        entry: coreAvailable ? '系统代理 127.0.0.1:7890' : '未连接',
        pipe: '\\\\.\\pipe\\hypernet-core',
        version: '0.1.0',
        tunnel: null,
        proxy: null,
        uptimeSeconds: 0,
        sessions: 0,
        requests: 0,
        adapters: 0,
      },
      // 桥接注册状态由 Tauri bridge_status 真实探测后回填；首帧不写死「已启用」。
      extensions: {
        edge: false,
        chrome: false,
      originConfigured: false,
      probed: false,
      probeFailed: false,
    },
    }
    // v4.51：启动时也要把已持久化的链路选择应用到 Core。否则用户安装后
    // 直接下载（没再去设置页拨开关）时出口池仍为空，任务只能走直连。
    if (tauri && this.enabledIfIndices().length > 0) void this.applyLinkSelection()
  }

  snapshot(): Snapshot {
    return this.state
  }

  subscribe(fn: (s: Snapshot) => void): () => void {
    this.listeners.add(fn)
    return () => this.listeners.delete(fn)
  }

  dispose(): void {
    window.clearInterval(this.timer)
    this.listeners.clear()
  }

  start(): void {
    this.timer = window.setInterval(() => this.tick(), 1000)
  }

  private tick(): void {
    const s = this.state
    this.elapsed++

    // 网卡重枚举（每 5s）：连接手机热点/插拔网线后，链路列表自动更新。
    // 异步执行，失败静默（浏览器预览 / Tauri 不可用时不打扰）。
    this.refreshCountdown--
    if (this.tauri && this.refreshCountdown <= 0 && !this.refreshing) {
      this.refreshCountdown = 5
      this.refreshing = true
      void this.refreshAdapters()
    }

    // 链路速率：向稳态基准做低通，叠加抖动，模拟真实波动
    for (const l of s.links) {
      if (!l.up || !l.enabled) {
        l.speed = 0
        continue
      }
      if (!this.liveEgress && !this.tauri) {
        // 仅浏览器预览模拟；真实客户端首帧前速率必须保持 0（HN-NEW-05），
        // 否则 Core 首份快照返回前会凭空出现模拟速率并污染累计字节。
        const target = baseSpeed(l.kind) * (0.82 + Math.random() * 0.36)
        l.speed = clamp(l.speed + (target - l.speed) * 0.35, 0.2, 60)
        // T-11：累计流量只在模拟模式按 tick 积分。真实模式下 Core 未上报
        // 累计字节，宁可留 0，也不能用瞬时速率凭空累加上去。
        l.totalBytes += l.speed * MB
      }
      if (l.latencyMs != null) {
        l.latencyMs = Math.max(4, Math.round(l.latencyMs + (Math.random() - 0.5) * 3))
      }
    }

    const enabled = s.links.filter((l) => l.enabled && l.up)
    s.totalSpeed = enabled.reduce((sum, l) => sum + l.speed, 0)

    // 曲线：滑动窗口
    s.history.a.push(enabled[0]?.speed ?? 0)
    s.history.total.push(s.totalSpeed)
    if (s.history.a.length > 60) s.history.a.shift()
    if (s.history.total.length > 60) s.history.total.shift()

    // 平均速率取窗口均值（避免展示写死的假数据）
    s.avgSpeed = s.history.total.reduce((x, y) => x + y, 0) / s.history.total.length

    // 下载推进：真实接管任务由 applyCoreStatus 全量刷新，tick 不推进演示进度。
    if (!this.liveDownloads) {
      const dl = this.download
      if (dl.status === 'active' && s.totalSpeed > 0) {
        dl.doneBytes = Math.min(dl.totalBytes, dl.doneBytes + s.totalSpeed * MB)
        dl.speed = s.totalSpeed
        const ratio = dl.doneBytes / dl.totalBytes
        dl.chunks = buildChunks(ratio, 14, ['a', 'b'])

        // 贡献按链路权重分摊。演示模式同步维护峰值/平均，让表格两列有内容
        // （真实客户端这两项由 Core 记录）。
        const share = enabled.map((l) => ({ id: l.id, speed: l.speed }))
        const sum = share.reduce((a, b) => a + b.speed, 0) || 1
        const prevPeak = new Map(dl.shares.map((s) => [s.id, s.peakSpeed ?? 0]))
        // dl.speed 单位是 MB/s，换算成 B/s 后再求耗时（漏掉 MB 换算会让
        // elapsedS 变成"字节/(MB/s)"这种离谱量级，平均值恒为 0）。
        const elapsedS = Math.max(
          1,
          dl.doneBytes / Math.max(0.001, dl.speed * 1024 * 1024),
        )
        dl.shares = share.map((x) => {
          const bytes = dl.doneBytes * (x.speed / sum)
          return {
            id: x.id,
            speed: x.speed,
            bytes,
            streams: 4,
            // 演示峰值取当前与历史的较大值，平均按已下载字节/时长。
            peakSpeed: Math.max(prevPeak.get(x.id) ?? 0, x.speed * 1.08),
            avgSpeed: bytes / (1024 * 1024) / elapsedS,
          }
        })
        // 整体峰值/平均同步维护（文件头展示）。
        dl.peakSpeed = Math.max(dl.peakSpeed ?? 0, dl.speed)
        dl.avgSpeed = dl.doneBytes / (1024 * 1024) / elapsedS
        dl.streams = buildStreams(dl)
      } else {
        dl.speed = 0
      }
    }

    // 应用加速随总带宽小幅波动（仅浏览器预览；真实客户端用 app.stats）
    for (const t of this.tauri ? [] : s.tasks) {
      if (t.kind === 'app' && t.running) {
        t.speed = clamp(t.speed + (Math.random() - 0.5) * 0.8, 0.4, 14)
        t.connections = Math.max(1, t.connections + (Math.random() > 0.7 ? (Math.random() > 0.5 ? 1 : -1) : 0))
      }
    }
    s.appConnections = s.tasks.reduce((n, t) => n + (t.kind === 'app' ? t.connections : 0), 0)

    if (this.tauri) {
      // 真实客户端不能把「界面开着的时间」当成加速时长，也不能把瞬时速率
      // 逐秒累加当成流量：这两项必须由 Core 的真实累计数据回填（见下方
      // applyCoreStatus）。只在确有加速流量的秒数累加有效时长。
      if (s.totalSpeed > 0) s.accelSeconds += 1
    } else {
      s.todayBytes += s.totalSpeed * MB
      s.accelSeconds += 1
    }
    if (s.totalSpeed > s.peakSpeed) s.peakSpeed = s.totalSpeed

    for (const fn of this.listeners) fn(s)
  }

  setLinkEnabled(id: LinkId, on: boolean): void {
    const l = this.state.links.find((x) => x.id === id)
    if (!l) return
    // 不允许把所有链路都关掉：Core 没有出口时只能退回默认路由，
    // 那会让"禁用 LAN"变成"聚合整体失效"而非"只用 WLAN"。
    if (!on && this.enabledIfIndices().length <= 1 && l.enabled) return
    // R-03：下发失败时回滚到点击前的开关状态，避免 UI 与 Core 出口池静默分歧。
    const before = new Map<LinkId, boolean>(this.state.links.map((x) => [x.id, x.enabled]))
    l.enabled = on
    if (!on) l.speed = 0
    persistLinkPrefs(this.state.links)
    for (const fn of this.listeners) fn(this.state)
    // 真实客户端必须把选择下发 Core；旧实现只改 UI，禁用 LAN 后下载仍绑 LAN。
    if (this.tauri) void this.applyLinkSelection(before)
  }

  /**
   * M-10：手动权重仅影响本地偏好存储，当前 UI 已禁用权重控件、Core 使用
   * 自动容量权重（SWRR）。保留本方法供未来 engine.egress.set_weights 接线：
   * 接线后需在此追加 RPC 下发，否则仍是假操作。
   */
  setLinkWeight(id: LinkId, w: number): void {
    const l = this.state.links.find((x) => x.id === id)
    if (!l) return
    l.weight = w
    persistLinkPrefs(this.state.links)
    for (const fn of this.listeners) fn(this.state)
  }

  enabledIfIndices(): number[] {
    return this.state.links
      .filter((l) => l.enabled && l.up && l.ifIndex > 0)
      .map((l) => l.ifIndex)
  }

  /**
   * 把当前启用链路子集应用到 Core 数据面。
   * R-03：失败不再只写控制台——回滚开关（若提供）并在设置页显示真实原因，
   * 成功时清除上一次错误。热插拔导致链路集合变化后也会重放。
   */
  private async applyLinkSelection(rollback?: Map<LinkId, boolean>): Promise<void> {
    // HN-03：每次下发递增版本；旧请求无论成功失败，只要已有更新的请求
    // 发出，就不得再改 UI（否则会用旧快照回滚掉用户最新选择）。
    const rev = ++this.linkApplyRev
    const stale = (): boolean => rev !== this.linkApplyRev
    const fail = (msg: string): void => {
      if (stale()) return
      if (rollback) {
        for (const l of this.state.links) l.enabled = rollback.get(l.id) ?? l.enabled
        persistLinkPrefs(this.state.links)
      }
      this.state.linkApplyError = msg
      console.warn('[HyperNet] 链路选择下发失败:', msg)
      for (const fn of this.listeners) fn(this.state)
    }
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      const r = await invoke<{ ok: boolean; error?: string }>('set_link_indices', {
        ifIndices: this.enabledIfIndices(),
      })
      if (stale()) return
      if (r && r.ok === false && r.error) {
        fail(r.error)
        return
      }
      if (this.state.linkApplyError !== null) {
        this.state.linkApplyError = null
        for (const fn of this.listeners) fn(this.state)
      }
    } catch (e) {
      fail(String(e))
    }
  }

  pauseDownload(id: string): void {
    const t = this.state.tasks.find((x) => x.id === id)
    // 真实接管任务的暂停必须由 Core 停止 curl 才有效；协议尚未提供
    // `download.pause`，此处直接返回，避免「本地显示已暂停、下一秒被
    // core_probe 覆盖为 running」的假操作。
    if (t && t.kind === 'download' && t.fromCore) return
    if (t && t.kind === 'download') t.status = 'paused'
    for (const fn of this.listeners) fn(this.state)
  }

  resumeDownload(id: string): void {
    const t = this.state.tasks.find((x) => x.id === id)
    if (t && t.kind === 'download' && t.fromCore) return
    if (t && t.kind === 'download') t.status = 'active'
    for (const fn of this.listeners) fn(this.state)
  }

  cancelDownload(id: string): void {
    // 乐观移除：立即从 UI 消失，并记入集合阻止 core_probe 把它拉回。
    const removed = this.state.tasks.find((x) => x.id === id)
    this.rememberCancelled(id)
    this.state.tasks = this.state.tasks.filter((x) => x.id !== id)
    for (const fn of this.listeners) fn(this.state)
    // 真正下发到 Core 停止 curl 下载；否则任务仍在跑、下一秒又被拉回。
    if (this.tauri) {
      // N-10：RPC 失败**或**成功但返回 false（如 task_not_found、Core 返回
      // 非 canceled）时都必须回滚，否则 UI 已消失而磁盘仍在写。
      const rollback = (): void => {
        if (!removed) return
        this.cancelledIds.delete(id)
        if (!this.state.tasks.some((x) => x.id === id)) {
          this.state.tasks = [removed, ...this.state.tasks]
        }
        for (const fn of this.listeners) fn(this.state)
      }
      void import('@tauri-apps/api/core')
        .then(({ invoke }) => invoke<boolean>('download_cancel', { taskId: id }))
        .then((ok) => {
          if (!ok) rollback()
        })
        .catch(rollback)
    }
  }

  clearCompletedDownloads(): void {
    // 乐观移除终态任务；Core 确认后完成，失败则由下次 core_probe 自然回填。
    // v4.82（R4-09）：UI 状态只有 active/paused/complete/error 四态
    //（Core 的 canceled 在 realDownloadTask 里映射为 error），'canceled' 是死分支。
    const done = (t: { kind: string; status?: string }): boolean =>
      t.kind === 'download' && (t.status === 'complete' || t.status === 'error')
    this.state.tasks = this.state.tasks.filter((t) => !done(t))
    for (const fn of this.listeners) fn(this.state)
    if (this.tauri) {
      void import('@tauri-apps/api/core')
        .then(({ invoke }) => invoke<{ removed: number }>('download_clear_completed'))
        .catch(() => {})
    }
  }

  clearDownload(id: string): void {
    // 只删终态：活跃任务必须走 cancel，否则 Core 仍在写盘而 UI 已失去句柄。
    const target = this.state.tasks.find(
      (t): t is DownloadTask => t.kind === 'download' && t.id === id,
    )
    if (!target) return
    if (target.status === 'active' || target.status === 'paused') return
    this.state.tasks = this.state.tasks.filter((t) => !(t.kind === 'download' && t.id === id))
    for (const fn of this.listeners) fn(this.state)
    if (this.tauri) {
      void import('@tauri-apps/api/core')
        .then(({ invoke }) => invoke('download_clear', { taskId: id }))
        .catch(() => {})
    }
  }

  /** 记录已取消 ID，并按上限 FIFO 淘汰最旧项（复审 N-10）。 */
  private rememberCancelled(id: string): void {
    this.cancelledIds.add(id)
    while (this.cancelledIds.size > MockSource.CANCELLED_ID_CAP) {
      const oldest = this.cancelledIds.values().next().value
      if (oldest === undefined) break
      this.cancelledIds.delete(oldest)
    }
  }

  applyBridgeStatus(status: BridgeStatus): void {
    this.state.extensions = {
      edge: status.edge_registered,
      chrome: status.chrome_registered,
      originConfigured: status.origin_configured,
      probed: status.probe_failed !== true,
      probeFailed: status.probe_failed === true,
      probeError: status.probe_error,
    }
    for (const fn of this.listeners) fn(this.state)
  }

  applyCoreStatus(probe: CoreStatusProbe): void {
    const c = this.state.core
    // Core 重启检测：uptime 回退说明进程已重启，任务 ID 从 dl-1 重新分配，
    // 旧的取消集合会永久误过滤同名新任务，必须清空（复审 N-10）。
    const uptime = probe.status?.uptime_seconds
    if (typeof uptime === 'number') {
      if (this.lastCoreUptime >= 0 && uptime < this.lastCoreUptime) {
        this.cancelledIds.clear()
      }
      this.lastCoreUptime = uptime
    }
    // R-04：Core 按帧预算裁剪任务时必须如实告诉用户，不能静默少显示。
    this.state.downloadsTruncated = probe.downloads_truncated === true
    // 真实接管任务：用 download.list 替换演示下载卡。
    // 每出口字节贡献来自引擎分块进度，是聚合加速是否生效的直接证据。
    const realTasks = (probe.downloads ?? []).filter((t) => {
      // 已主动取消的任务不再复活（Core 仍保留其 canceled 记录）。
      if (this.cancelledIds.has(t.task_id)) return false
      if (t.state === 'canceled') return false
      return true
    })
    /**
     * 接管下载按出口汇总的瞬时速率（MB/s）。
     * 接管走 curl --interface 直连，不经过 8080 代理，因此不会计入
     * egress.bytes_per_sec；必须由任务的每出口贡献回填，否则总览页
     * 聚合速率/吞吐曲线恒为 0，无法观察聚合效果。
     */
    const handoffByLink = new Map<LinkId, number>()
    let realDownloads: DownloadTask[] = []
    if (realTasks.length > 0) {
      this.liveDownloads = true
      realDownloads = realTasks.map((t) => realDownloadTask(t, this.state.links))
      const appTasks = this.state.tasks.filter((t) => t.kind === 'app')
      // 最新任务在前；同一任务下次轮询用新对象整体替换，避免旧进度残留。
      this.state.tasks = [...realDownloads.reverse(), ...appTasks]
      const allSpeed = realDownloads
        .filter((d) => !d.direct)
        .reduce((sum, d) => sum + d.speed, 0)
      if (allSpeed > this.state.peakSpeed) this.state.peakSpeed = allSpeed
      // 仅活跃且确有出口归属的任务参与链路回填；直连任务没有链路证据。
      for (const d of realDownloads) {
        if (d.direct || d.status !== 'active') continue
        for (const sh of d.shares) {
          handoffByLink.set(sh.id, (handoffByLink.get(sh.id) ?? 0) + sh.speed)
        }
      }
    } else if (this.liveDownloads) {
      // 接入过真实任务后列表清空：保持空下载区，不再退回演示卡。
      // 旧实现退回 ubuntu ISO 演示卡，用户取消任务后会看到"任务又出现了"。
      // 演示卡只在从未接入真实任务时（liveDownloads=false）显示。
      this.state.tasks = this.state.tasks.filter((t) => t.kind === 'app')
    }
    /**
     * 出口 IP 未匹配到链路的份额（shares.id === 'other'）按启用链路均摊。
     * 这些字节确实来自真实出口，仅 UI 无法把源 IP 映射到具体链路；
     * 均摊保证总速率守恒（下载页仍展示未均摊的真实 per_egress_bytes）。
     */
    const otherKey = 'other' as LinkId
    const otherSpeed = handoffByLink.get(otherKey) ?? 0
    if (otherSpeed > 0) {
      handoffByLink.delete(otherKey)
      const enabled = this.state.links.filter((l) => l.enabled && l.up)
      if (enabled.length > 0) {
        const per = otherSpeed / enabled.length
        for (const l of enabled) handoffByLink.set(l.id, (handoffByLink.get(l.id) ?? 0) + per)
      }
    }
    // 真实链路速率 = 代理出口吞吐 + 接管下载在该出口的贡献。
    // 两者是**可并存的两条通路**：系统代理（浏览器/Steam 走 8080）与
    // curl --interface 直连（接管下载）可同时占用同一物理出口，字节并不重叠，
    // 因此必须相加。早期实现按「互斥」取 max()，在代理浏览与接管下载并发时
    // 会丢弃较小一路、低估真实聚合吞吐。
    const egress = probe.tunnel?.egress ?? null
    const proxyByLink = new Map<LinkId, number>()
    if (egress && egress.length > 0) {
      for (const e of egress) {
        const l = this.state.links.find((x) => x.ifIndex === e.if_index)
        if (l) proxyByLink.set(l.id, (e.bytes_per_sec ?? 0) / MB)
      }
    }
    if (proxyByLink.size > 0 || handoffByLink.size > 0) {
      this.liveEgress = true
      for (const l of this.state.links) {
        const proxy = proxyByLink.get(l.id) ?? 0
        const handoff = handoffByLink.get(l.id) ?? 0
        l.speed = clamp(proxy + handoff, 0, 1000)
      }
    } else if (this.tauri) {
      // 真实客户端：Core 在线但代理/数据面未启动（egress 为空）时，绝不回退
      // 模拟速率——否则会凭空显示 41 MB/s 的"聚合吞吐"，让用户误以为已生效。
      this.liveEgress = true
      for (const l of this.state.links) l.speed = 0
    } else {
      this.liveEgress = false
    }
    // 应用加速：真实进程级数据（app.stats）。
    // 口径：proxied > 0 才算真的被加速；connections > 0 但 proxied === 0
    // 说明该进程在直连——Steam/WeGame 自带网络栈、不读系统代理，就是这种状态。
    const appsProbe = probe.apps ?? null
    if (appsProbe) {
      const byExe = new Map<string, NonNullable<CoreStatusProbe['apps']>['apps'][number]>()
      for (const a of appsProbe.apps ?? []) {
        if (!a.exe) continue
        // 同一 exe 可能有多个进程（Steam 有 steamwebhelper 等），合并统计。
        const prev = byExe.get(a.exe)
        if (prev) {
          prev.connections += a.connections
          prev.proxied += a.proxied
          prev.proxied_bytes += a.proxied_bytes
          prev.bytes_per_sec += a.bytes_per_sec
        } else {
          byExe.set(a.exe, { ...a })
        }
      }
      for (const r of this.state.rules) {
        const hit = byExe.get(r.exe.toLowerCase())
        r.running = !!hit
        r.connections = hit?.connections ?? 0
        r.proxied = hit?.proxied ?? 0
        r.speed = (hit?.bytes_per_sec ?? 0) / MB
      }
      // 应用卡：Steam / WeGame 用真实进程数据；进程不在则显示未运行。
      const appTasks = this.state.tasks.filter((t) => t.kind === 'app') as AppTask[]
      for (const t of appTasks) {
        const hit = byExe.get(t.exe.toLowerCase())
        t.running = !!hit
        t.connections = hit?.connections ?? 0
        t.speed = (hit?.bytes_per_sec ?? 0) / MB
        // 「命中规则」= 真正经代理的连接数（0 表示规则没起作用）。
        t.rules = hit?.proxied ?? 0
      }
      this.state.appConnections = appTasks.reduce((n, t) => n + t.connections, 0)
      this.state.rulesHit = this.state.rules.filter((r) => (r.proxied ?? 0) > 0).length
      // 「经代理流量」= 代理侧按 PID 累计字节（Core 启动至今，非"今日"）。
      this.state.todayAppBytes = (appsProbe.apps ?? []).reduce(
        (n, a) => n + (a.proxied_bytes ?? 0),
        0,
      )
    }
    // 「今日加速」字段沿用旧名，口径实为「Core 本次启动以来」：
    // 真实接管下载字节 + 代理侧累计的经代理字节，UI 标签已改为「本次运行加速」。
    // 早期实现在这里累加瞬时速率，界面开着不动也会涨到"1.4GB"，不是真实数据。
    this.state.todayBytes =
      realDownloads
        .filter((d) => !d.direct)
        .reduce((n, d) => n + d.doneBytes, 0) + this.state.todayAppBytes
    // 「已完成任务」= download.list 中 state=completed 的真实数量（含本次会话之前完成的）。
    this.state.completedTasks = (probe.downloads ?? []).filter((t) => t.state === 'completed').length
    // 数据面状态（真实值，来自 Core 的 TunnelManager / ProxyManager）
    c.tunnel = probe.tunnel ?? null
    c.proxy = probe.proxy ?? null
    if (probe.running && probe.status) {
      c.running = true
      c.mode = probe.status.mode
      c.version = probe.status.server_version
      c.uptimeSeconds = probe.status.uptime_seconds
      c.sessions = probe.status.sessions
      c.requests = probe.status.requests_handled
      c.adapters = probe.status.adapters
      c.entry = probe.status.mode === 'service' ? '系统代理（服务模式）' : '系统代理（控制台模式）'
      c.error = undefined
    } else {
      c.running = false
      c.mode = 'unknown'
      c.entry = '未连接'
      c.uptimeSeconds = 0
      c.sessions = 0
      c.requests = 0
      c.adapters = 0
      c.error = probe.error
    }
    for (const fn of this.listeners) fn(this.state)
  }

  /**
   * 重新枚举网卡并合并进链路列表（每 5s 由 tick 触发）。
   *
   * 枚举失败静默保留现状；枚举结果为空也保留现状（避免瞬时失败清空
   * 整个链路面板）。合并规则见 mergeLinks。
   */
  private async refreshAdapters(): Promise<void> {
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      const raw = await invoke<RawAdapter[]>('list_adapters')
      const fresh = adaptersToLinks(raw ?? [], true)
      if (fresh.length > 0) {
        const merged = mergeLinks(this.state.links, fresh)
        const changed =
          merged.length !== this.state.links.length ||
          merged.some((l, i) => {
            const o = this.state.links[i]
            return (
              !o ||
              o.ifIndex !== l.ifIndex ||
              o.ipv4 !== l.ipv4 ||
              o.up !== l.up ||
              o.name !== l.name ||
              o.description !== l.description ||
              o.kind !== l.kind
            )
          })
        if (changed) {
          this.state.links = merged
          console.info('[HyperNet] 链路列表已刷新:', merged.map((l) => `${l.name}#${l.ifIndex}`).join(', '))
          for (const fn of this.listeners) fn(this.state)
          // R-03：网卡热插拔会改变 IfIndex/IP，Core 出口池里的旧索引随之失效。
          // 链路集合变化时重放一次用户勾选（5s 枚举节流本身即防抖）。
          if (this.tauri) void this.applyLinkSelection()
        }
      }
    } catch (e) {
      console.warn('[HyperNet] 网卡重枚举失败（保留现状）：', e)
    } finally {
      this.refreshing = false
    }
  }
}

export function createDataSource(links: Link[], coreAvailable = true, tauri = false): DataSource {
  // HN-NEW-07：真实客户端网卡枚举为空时不能回退到演示网卡（否则会展示
  // 示例 WLAN/手机热点身份与模拟延迟）。只有浏览器预览才允许 demoLinks()。
  const src = new MockSource(tauri ? links : links.length ? links : demoLinks(), coreAvailable, tauri)
  src.start()
  return src
}

/** 把 Tauri `list_adapters` 的返回映射成 UI 的 Link 模型。 */
export interface RawAdapter {
  if_index: number
  name: string
  description: string
  /** IP_ADAPTER_ADDRESSES.AdapterName（GUID），跨 IP 变化稳定 */
  guid: string
  ipv4: string | null
  prefix_length: number | null
  mtu: number
  if_type: number
  oper_status: number
  looks_virtual: boolean
}

export function adaptersToLinks(adapters: RawAdapter[], realClient = false): Link[] {
  const isUp = (a: RawAdapter) => a.oper_status === 1
  const isLoopback = (a: RawAdapter) =>
    /loopback|回环/i.test(a.name) || (a.if_type === 24 && !a.ipv4)
  /** 虚拟网卡不作为聚合链路：Hyper-V / VMware / TAP / Wintun 的"带宽"是宿主机内存；
   *  HyperNet 自身创建的 tun2socks Tunnel 也是虚拟适配器——它是聚合后的入口，
   *  真实流量仍走 LAN/WLAN 物理网卡，不能把它当成一条出口链路展示。 */
  const isVirtual = (a: RawAdapter) =>
    a.looks_virtual ||
    /hyper-?v|hypernet|vethernet|vmware|virtualbox|virtual adapter|tap-|wintun|tun2socks|tunnel|npcap|loopback|bluetooth|蓝牙/i.test(
      `${a.name} ${a.description}`,
    )

  const usable = adapters.filter((a) => isUp(a) && a.ipv4 && !isLoopback(a))
  const physical = usable.filter((a) => !isVirtual(a))
  // 物理网卡优先；只有在没有物理网卡时才退回（例如纯虚拟化环境）
  const picked = physical.length > 0 ? physical : usable

  const kindOf = (a: RawAdapter): Link['kind'] => {
    const d = `${a.name} ${a.description}`.toLowerCase()
    if (/wi-?fi|wifi|wireless|802\.11|wlan/.test(d)) return 'WIFI'
    if (/usb|tether|rndis|手机|iphone/.test(d)) return 'USB'
    if (/ethernet|以太网|realtek|i219|i225|i226|gbe/.test(d)) return 'ETH'
    return 'NET'
  }

  const ids: LinkId[] = ['a', 'b', 'c']
  const links: Link[] = picked.slice(0, 3).map((a, i) => {
    const kind = kindOf(a)
    // M-11：真实客户端没有 RTT/丢包探测（EgressHealthResult 无对应字段），
    // 按类型估算延迟再按实测渲染会误导用户。真实链路显示 null → UI 渲染"—"；
    // 仅演示模式保留估算值以展示界面效果。
    const latency = realClient ? null : kind === 'ETH' ? 3 : kind === 'USB' ? 65 : kind === 'WIFI' ? 12 : 20
    return {
      id: ids[i],
      name: a.name || a.description || `链路 ${i + 1}`,
      kind,
      ifIndex: a.if_index,
      guid: a.guid ?? '',
      ipv4: a.ipv4,
      mtu: a.mtu ?? 0,
      description: a.description,
      up: true,
      enabled: true,
      // T-11：真实客户端的速率必须等 Core 快照；预填模拟基准会让首秒
      // 曲线和累计流量包含并不存在的字节。
      speed: realClient ? 0 : baseSpeed(kind),
      latencyMs: latency,
      lossPct: 0,
      totalBytes: 0,
      weight: 1,
    }
  })

  // 按 GUID 恢复用户之前分配的 slot/启用态：LAN 消失后 WLAN 不再顶到 a 的颜色，
  // 禁用过的网卡重新出现也不会悄悄重新参与聚合；热点重连换 IP 也不丢失勾选。
  const prefs = loadLinkPrefs()
  const used = new Set<LinkId>()
  for (const l of links) {
    // 新主键（GUID）优先；旧版 IPv4 主键记录存在时沿用一次并迁移到 GUID，
    // 之后即便热点重连换 IP，偏好仍稳定命中。
    const newKey = linkPrefKey(l)
    const legacyKey = l.ipv4 ? `ip:${l.ipv4}` : `if:${l.ifIndex}:${l.name}`
    let pref = prefs[newKey]
    if (!pref && prefs[legacyKey]) {
      pref = prefs[legacyKey]
      delete prefs[legacyKey]
    }
    if (pref && ids.includes(pref.id) && !used.has(pref.id)) {
      l.id = pref.id
      l.enabled = pref.enabled
      l.weight = pref.weight
    } else {
      const free = ids.find((id) => !used.has(id))
      if (free) l.id = free
    }
    used.add(l.id)
    prefs[newKey] = { id: l.id, enabled: l.enabled, weight: l.weight }
  }
  saveLinkPrefs(prefs)
  return links
}
