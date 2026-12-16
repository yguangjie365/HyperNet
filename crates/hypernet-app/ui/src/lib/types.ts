/**
 * 前端数据模型。
 *
 * 字段语义与 `crates/hypernet-protocol` 保持一致（协议为唯一真源）；
 * Core 服务就绪后，由 IPC 适配层把 `engine.*` / `download.*` 响应映射到这些类型。
 */

/** `other` = 未归属到具体物理网卡的出口份额，必须中性展示，不能借用链路色。 */
export type LinkId = 'a' | 'b' | 'c' | 'other'

export type LinkKind = 'WIFI' | 'USB' | 'ETH' | 'NET'

export interface Link {
  id: LinkId
  /** 用户可见名称（可自定义，缺省为系统网卡名） */
  name: string
  kind: LinkKind
  ifIndex: number
  /** 网卡 GUID（跨 DHCP 续租/热点重连稳定），链路偏好持久化主键 */
  guid: string
  ipv4: string | null
  /** 接口 MTU（字节），来自 GetAdaptersAddresses；0 = 驱动未上报 */
  mtu: number
  /** 驱动描述，如 "Intel AX211" */
  description: string
  up: boolean
  enabled: boolean
  /** 当前速率，MB/s */
  speed: number
  latencyMs: number | null
  lossPct: number
  /** 本会话累计字节 */
  totalBytes: number
  /** 调度权重 */
  weight: number
}

export type DownloadStatus = 'active' | 'paused' | 'complete' | 'error'

export interface LinkShare {
  id: LinkId
  bytes: number
  speed: number
  streams: number
  /** 该链路本次任务的峰值速率（MB/s）。任务完成后 speed 归零，靠它回看。 */
  peakSpeed: number
  /** 该链路本次任务的平均速率 = 字节 / 任务运行时长（MB/s）。 */
  avgSpeed: number
  /** 旧 Core 的单流任务没有 per_egress_bytes，只能按 egress 列表估算。 */
  estimated?: boolean
}

export interface Chunk {
  /** chunk 序号（1-based），与连接明细一一对应 */
  n: number
  status: 'pending' | 'active' | 'done'
  /** 归属链路；未归属为 null（必须显示为中性灰，不能借用 accent） */
  link: LinkId | null
}

export interface DownloadTask {
  kind: 'download'
  id: string
  name: string
  /** 扩展名徽章，如 ISO / ZIP */
  ext: string
  totalBytes: number
  doneBytes: number
  speed: number
  status: DownloadStatus
  /** 任务开始时刻（Unix 秒，0=未知）。v4.82：给「最近」语义提供真实时间。 */
  startedAt?: number
  savePath: string
  resumable: boolean
  /**
   * 任务来自 Core 的真实接管（download.list），而非演示数据。
   * 真实任务的暂停/继续必须下发 Core 才生效；在补齐 `download.pause/resume`
   * RPC 之前，UI 对其不提供暂停操作，避免「点了没反应、1 秒后复活」的假操作。
   */
  fromCore?: boolean
  /** 失败原因（Core 的 `error` 字段）。error 状态时用于渲染错误条。 */
  error?: string
  /**
   * 本次任务的峰值/平均速率（MB/s）。完成后 `speed` 归零，
   * 这两项是用户判断"加速到底有多大效果"的唯一依据。
   */
  peakSpeed?: number
  avgSpeed?: number
  /**
   * Core 无可用出口时接管任务走系统直连：没有任何链路贡献证据，
   * 不能计入"今日加速"/峰值，也不应伪装成"未归属的加速流量"。
   */
  direct?: boolean
  /** 各链路字节/速率/流数 */
  shares: LinkShare[]
  chunks: Chunk[]
  streams: StreamRow[]
}

export interface StreamRow {
  id: number
  link: LinkId
  chunk: number
  rangeStart: number
  speed: number
}

export interface AppTask {
  kind: 'app'
  id: string
  app: 'steam' | 'wegame' | 'other'
  name: string
  exe: string
  running: boolean
  connections: number
  speed: number
  rules: number
}

export type Task = DownloadTask | AppTask

export interface AppRule {
  exe: string
  label: string
  strategy: string
  connections: number
  enabled: boolean
  link: LinkId | null
  /** 进程是否在运行（来自 Core 的 app.stats；undefined = 未接入统计） */
  running?: boolean
  /** 其中经本代理的连接数：>0 才算真的被加速 */
  proxied?: number
  /** 经代理的瞬时速率（MB/s） */
  speed?: number
}

export interface Snapshot {
  links: Link[]
  tasks: Task[]
  rules: AppRule[]

  /** 聚合速率 MB/s */
  totalSpeed: number
  avgSpeed: number
  peakSpeed: number
  /** 曲线：每秒一个采样点，归一化后由图表绘制 */
  history: { a: number[]; total: number[] }

  todayBytes: number
  savedSeconds: number
  completedTasks: number
  /** Core download.list 因帧预算被裁剪/摘要化，UI 需提示仅保留最近任务 */
  downloadsTruncated: boolean
  /** 链路勾选下发 Core 失败的真实原因；开关已回滚，非空时必须显示 */
  linkApplyError: string | null
  /** 运行期应用加速流量（Core 本次启动以来，非自然日） */
  todayAppBytes: number
  appConnections: number
  rulesHit: number
  accelSeconds: number

  core: {
    running: boolean
    /** Core 运行模式：service（已装服务，开机自启）/ console（手动启动） */
    mode: string
    /** 流量入口描述，如 "系统代理 127.0.0.1:7890" */
    entry: string
    pipe: string
    version: string
    /** 数据面（tun2socks + TUN）运行状态，由 Core 真实探测回填；未探测时为 null */
    tunnel: {
      running: boolean
      tun_name: string
      if_index: number | null
      tun2socks_pid: number | null
      proxy_port: number | null
      error: string | null
      /** 出口池健康快照（Core 内置代理运行时才有值） */
      egress?:
        | {
            if_index: number
            name: string
            ipv4: string | null
            busy: number
            consec_fail: number
            cooling: boolean
            cooldown_left_ms: number
            /** Core 出口窗口吞吐（字节/秒）；旧 Core 缺字段按 0 处理 */
            bytes_per_sec?: number
            /** v4.66 出口累计上/下行字节 */
            upload_bytes?: number
            download_bytes?: number
            /** v4.67 链路质量（样本不足 confidence=0） */
            rtt_ms?: number
            loss_rate?: number
            health_score?: number
            confidence?: number
          }[]
        | null
    } | null
    /** Core 内置代理状态；链路开关可能自动启动它（不写系统代理）。 */
    proxy: {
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
            upload_bytes?: number
            download_bytes?: number
            rtt_ms?: number
            loss_rate?: number
            health_score?: number
            confidence?: number
          }[]
        | null
    } | null
    /** 以下字段来自 Core 的 engine.status；未连上时为 0 */
    uptimeSeconds: number
    sessions: number
    requests: number
    adapters: number
    /** 最近一次探测失败原因（running=false 时可能有值） */
    error?: string
  }
  /**
   * Native Messaging 桥接注册状态（真实探测，来自 Tauri bridge_status）。
   * 不再写死「扩展 v1.0.2 已启用」——桌面端无法探测浏览器扩展自身是否启用。
   */
  extensions: {
    edge: boolean
    chrome: boolean
    /** allowed_origins 已填入真实扩展 ID（而非占位符） */
    originConfigured: boolean
    /** 是否已成功探测（未探测时 UI 显示「检测中/未连接」而非「已启用」） */
    probed: boolean
    /** T-14：探测命令本身失败，与「host 未注册」是不同事实 */
    probeFailed: boolean
    probeError?: string
  }
}

export function findDownload(s: Snapshot): DownloadTask | null {
  // 优先进行中任务；否则返回最近完成的任务（供下载页回看聚合统计）。
  const downloads = s.tasks.filter((x) => x.kind === 'download') as DownloadTask[]
  return downloads.find((t) => t.status === 'active' || t.status === 'paused') ?? downloads[0] ?? null
}

export function linkById(s: Snapshot, id: LinkId): Link | undefined {
  return s.links.find((l) => l.id === id)
}
