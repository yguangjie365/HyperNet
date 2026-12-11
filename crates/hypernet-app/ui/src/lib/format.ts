/** 数值格式化。设计规范要求「数值与单位分离」：数值用 mono 大字，单位小字弱化。 */

const KB = 1024

export function fmtBytes(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0 B'
  if (n < KB) return `${Math.round(n)} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let v = n / KB
  let i = 0
  while (v >= KB && i < units.length - 1) {
    v /= KB
    i++
  }
  const digits = v >= 100 ? 0 : 1
  return `${v.toFixed(digits)} ${units[i]}`
}

/** 速率拆成数值与单位，分别用 38px / 13px 渲染。 */
export function splitSpeed(mbps: number): { v: string; u: string } {
  if (!Number.isFinite(mbps) || mbps <= 0) return { v: '0.0', u: 'MB/s' }
  if (mbps < 1) return { v: (mbps * 1024).toFixed(0), u: 'KB/s' }
  const digits = mbps >= 100 ? 0 : 1
  return { v: mbps.toFixed(digits), u: 'MB/s' }
}

export function fmtSpeed(mbps: number): string {
  const { v, u } = splitSpeed(mbps)
  return `${v} ${u}`
}

export function fmtDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return '—'
  const s = Math.round(seconds)
  const h = Math.floor(s / 3600)
  const m = Math.floor((s % 3600) / 60)
  const sec = s % 60
  if (h > 0) return `${h}h ${m}m`
  if (m > 0) return `${m}m ${sec}s`
  return `${sec}s`
}

/** 拆成 { num, unit } 便于在统计条里分别排版，如 "8" + "m" + "24" + "s" */
export function splitDuration(seconds: number): [string, string][] {
  const s = Math.max(0, Math.round(seconds))
  const h = Math.floor(s / 3600)
  const m = Math.floor((s % 3600) / 60)
  const sec = s % 60
  if (h > 0) return [[String(h), 'h'], [String(m), 'm']]
  return [[String(m), 'm'], [String(sec), 's']]
}

export function pct(part: number, whole: number): number {
  if (!whole) return 0
  return Math.round((part / whole) * 100)
}

/**
 * 下载进度百分比（审查项 17）：未完成时封顶 99%，避免 99.6% 被四舍五入成
 * 100% 却仍显示「进行中」的矛盾；只有终态 complete 才显示 100%。
 */
export function progressPct(part: number, whole: number, complete: boolean): number {
  if (!whole) return 0
  if (complete) return 100
  return Math.min(99, Math.round((part / whole) * 100))
}

/** 剩余时间：不足 1 分钟显示 <1m，避免一律向上取整成「1m」（审查项 17）。 */
export function fmtRemain(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return ''
  const s = Math.round(seconds)
  if (s < 60) return '<1m'
  const m = Math.ceil(s / 60)
  if (m < 60) return `${m}m`
  return `${Math.floor(m / 60)}h ${m % 60}m`
}

export function pad2(n: number): string {
  return String(n).padStart(2, '0')
}

/** 扩展名 -> 徽章文字（最长 4 字符） */
export function extBadge(name: string): string {
  const dot = name.lastIndexOf('.')
  if (dot < 0 || dot === name.length - 1) return 'FILE'
  return name.slice(dot + 1, dot + 5).toUpperCase()
}
