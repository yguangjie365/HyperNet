import type { Snapshot } from '../lib/types'

/** 视图统一契约：创建一次 DOM，数据变化时局部更新。 */
export interface View {
  el: HTMLElement
  update(s: Snapshot): void
}
