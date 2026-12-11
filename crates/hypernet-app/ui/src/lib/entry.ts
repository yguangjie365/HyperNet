/**
 * 流量入口状态的唯一真源。
 *
 * 背景（代码审查项 8）：此前标题栏、状态栏、侧栏各自用
 * `tunnel.running || totalSpeed > 0`、`core.entry`、另一套条件分别推断
 * 入口状态，导致三类矛盾：
 *   - 系统代理已启用但当前无下载（速率为 0）时，标题栏误报「数据面未运行」；
 *   - TUN 运行时状态栏仍显示「系统代理」；
 *   - 侧栏描述与另两处不一致。
 *
 * 这里把判断收敛到一个纯函数，四处只读它的结果。判断依据是三层客观事实，
 * 不依赖瞬时速率：
 *   1. TUN 数据面（core.tunnel.running）—— E2，最高优先级；
 *   2. 系统代理意图（localStorage hypernet.sysproxy）—— E1，由设置页开关写入；
 *   3. Core 服务本身是否运行。
 */

import type { Snapshot } from './types'

export type EntryMode = 'tun' | 'proxy' | 'none'

export interface EntryState {
  /** 当前生效的流量入口模式 */
  mode: EntryMode
  /** 数据面是否已启用（与瞬时速率无关：空闲但已启用仍为 true） */
  active: boolean
  /** 一行说明，供状态栏 / 侧栏使用 */
  detail: string
  /** 短标签，供标题栏胶囊使用 */
  badge: string
  /** 是否有 ≥2 条物理链路参与聚合 */
  aggregated: boolean
  /** 参与聚合的物理链路数 */
  linkCount: number
}

function systemProxyOn(): boolean {
  try {
    return localStorage.getItem('hypernet.sysproxy') === '1'
  } catch {
    return false
  }
}

/**
 * v4.65 严格互斥的判定真源（纯函数，便于单测）。
 *
 * 两个入口不能同时生效：E1 = 系统代理，E2 = TUN 数据面。
 * - 开 E1 时若 TUN 正在运行 → 必须先停 E2（`closeBefore='tun'`）
 * - 开 E2 时若系统代理已启用 → 必须先关 E1（`closeBefore='proxy'`）
 * - 关闭任一入口、或目标入口本就未开 → 无需互斥动作
 */
export type EntryConflict = 'tun' | 'proxy' | null

export function entryConflictFor(
  target: 'proxy' | 'tun',
  enabling: boolean,
  tunRunning: boolean,
  proxyOn: boolean,
): EntryConflict {
  if (!enabling) return null
  if (target === 'proxy') return tunRunning ? 'tun' : null
  return proxyOn ? 'proxy' : null
}

export function getEntryState(s: Snapshot): EntryState {
  const t = s.core.tunnel
  const linkCount = s.links.filter((l) => l.enabled && l.up).length
  const base = { linkCount, aggregated: linkCount >= 2 }

  if (t?.running) {
    return {
      ...base,
      mode: 'tun',
      active: true,
      detail: `入口 TUN · 全局分流（IfIndex ${t.if_index ?? '—'}）`,
      badge: 'TUN 全局分流',
    }
  }

  // v4.51：链路开关在入口未启用时也会启动 Core 内置代理来准备出口池，
  // 此时下载已经能归属到物理链路，不能再显示「入口未启用」。
  const proxyRunning = s.core.proxy?.running === true
  if (s.core.running && proxyRunning && systemProxyOn()) {
    return {
      ...base,
      mode: 'proxy',
      active: true,
      detail: '入口 系统代理 · HTTP/HTTPS',
      badge: '系统代理',
    }
  }

  if (s.core.running && proxyRunning) {
    return {
      ...base,
      mode: 'proxy',
      active: true,
      detail: '入口 内置代理 · 下载链路已就绪（系统代理未启用）',
      badge: '链路就绪',
    }
  }

  if (s.core.running) {
    return {
      ...base,
      mode: 'none',
      active: false,
      detail: '入口未启用',
      badge: '入口未启用',
    }
  }

  return {
    ...base,
    mode: 'none',
    active: false,
    detail: '未连接',
    badge: '未连接',
  }
}
