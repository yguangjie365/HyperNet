/** 最小 DOM shim，side-effect import，必须在所有 UI 模块之前执行。 */
class El {
  tag: string
  children: El[] = []
  className = ''
  style: Record<string, string> = {}
  dataset: Record<string, string> = {}
  title = ''
  textContent = ''
  _text = ''
  constructor(tag: string) { this.tag = tag }
  appendChild(c: any) { this.children.push(c); return c }
  append(...c: any[]) { c.forEach((x) => (x == null ? null : this.appendChild(x instanceof Node ? x : { _text: String(x), children: [], textContent: '', style: {}, className: '', visibleText: String(x) }))) }
  removeChild(c: any) { const i = this.children.indexOf(c); if (i >= 0) this.children.splice(i, 1) }
  get firstChild() { return this.children[0] ?? null }
  get classList() {
    const self = this
    return {
      add(...c: string[]) { const s = new Set(self.className.split(/\s+/).filter(Boolean)); c.forEach((x) => s.add(x)); self.className = [...s].join(' ') },
      remove(...c: string[]) { const s = new Set(self.className.split(/\s+/).filter(Boolean)); c.forEach((x) => s.delete(x)); self.className = [...s].join(' ') },
      toggle(c: string, on?: boolean) { const s = new Set(self.className.split(/\s+/).filter(Boolean)); const add = on === undefined ? !s.has(c) : on; add ? s.add(c) : s.delete(c); self.className = [...s].join(' ') },
      contains(c: string) { return self.className.split(/\s+/).includes(c) },
    }
  }
  replaceChildren(...c: any[]) { this.children = []; c.forEach((x) => x && this.appendChild(x)) }
  set innerHTML(v: string) { this._text = String(v).replace(/<[^>]*>/g, '') }
  get innerHTML() { return this._text }
  setAttribute() {}
  /** h() 用 addEventListener 绑事件；shim 记录句柄，供 dispatch 触发。 */
  _listeners: Record<string, ((e: any) => void)[]> = {}
  addEventListener(t: string, fn: (e: any) => void) { (this._listeners[t] ||= []).push(fn) }
  dispatch(t: string) {
    for (const fn of this._listeners[t] || []) fn({ preventDefault() {}, stopPropagation() {}, key: '', target: this })
  }
  querySelector(sel: string): El | null {
    if (!sel.startsWith('.')) return null
    const cls = sel.slice(1)
    const find = (e: El): El | null => {
      // 文本节点（append 包装出的纯文本对象）没有 className，按无类名处理。
      if ((e.className || '').split(/\s+/).includes(cls)) return e
      for (const c of e.children || []) { const r = find(c); if (r) return r }
      return null
    }
    return find(this)
  }
  get text() {
    return (this._text || this.textContent) + this.children.map((c) => c.text).join('')
  }
  get visibleText(): string {
    if (this.style.display === 'none') return ''
    return (this._text || this.textContent) + this.children.map((c) => c.visibleText).join('')
  }
}
;(globalThis as any).El = El
;(globalThis as any).Node = El
;(globalThis as any).window = {
  matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} }),
  setInterval: (fn: () => void) => (globalThis as any).setInterval(fn, 1e9),
  clearInterval: (id: any) => (globalThis as any).clearInterval(id),
  location: { href: 'http://localhost' },
}
;(globalThis as any).document = {
  createElement: (tag: string) => new El(tag),
  // SVG 组件（合并图/速率曲线）走 createElementNS；shim 只关心结构与文本，
  // 命名空间不影响断言，直接复用 El。
  createElementNS: (_ns: string, tag: string) => new El(tag),
  createTextNode: (t: string) => { const e = new (globalThis as any).El('#text'); e._text = String(t); return e },
}
