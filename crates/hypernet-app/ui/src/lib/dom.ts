/**
 * 极简 DOM 渲染工具。
 *
 * 不引入框架：5 个页面 + 每秒刷新一次的速率数据，用「创建一次、局部更新文本」
 * 的方式比全量重绘更稳（不会丢焦点、不闪烁），也避免 React 的运行时体积。
 */

export type Child = Node | string | number | null | undefined | false

type Props = Record<string, unknown>

export function h(tag: string, props?: Props | null, ...children: Child[]): HTMLElement {
  const el = document.createElement(tag)

  if (props) {
    for (const [key, value] of Object.entries(props)) {
      if (value == null || value === false) continue

      if (key === 'class') {
        el.className = String(value)
      } else if (key === 'html') {
        el.innerHTML = String(value)
      } else if (key === 'dataset' && typeof value === 'object') {
        Object.assign(el.dataset, value as Record<string, string>)
      } else if (key === 'style' && typeof value === 'object') {
        Object.assign(el.style, value as Partial<CSSStyleDeclaration>)
      } else if (key.startsWith('on') && typeof value === 'function') {
        el.addEventListener(key.slice(2).toLowerCase(), value as EventListener)
      } else if (typeof value === 'boolean') {
        if (value) el.setAttribute(key, '')
      } else {
        el.setAttribute(key, String(value))
      }
    }
  }

  append(el, children)
  return el
}

export function append(parent: Node, children: Child[]): void {
  for (const c of children) {
    if (c == null || c === false) continue
    parent.appendChild(c instanceof Node ? c : document.createTextNode(String(c)))
  }
}

export function frag(...children: Child[]): DocumentFragment {
  const f = document.createDocumentFragment()
  append(f, children)
  return f
}

/** 生成内联 SVG 图标（lucide 风格，stroke 描边）。 */
export function icon(
  markup: string,
  size = 15,
  strokeWidth = 1.5,
  viewBox = '0 0 24 24',
): SVGSVGElement {
  const wrap = document.createElement('div')
  wrap.innerHTML =
    `<svg viewBox="${viewBox}" width="${size}" height="${size}" fill="none" ` +
    `stroke="currentColor" stroke-width="${strokeWidth}" ` +
    `stroke-linecap="round" stroke-linejoin="round">${markup}</svg>`
  return wrap.firstElementChild as SVGSVGElement
}

/** 生成 SVG 片段（用于图表等需要精细控制的场景）。 */
export function svgSnippet(width: number, height: number, inner: string): SVGSVGElement {
  const wrap = document.createElement('div')
  wrap.innerHTML = `<svg viewBox="0 0 ${width} ${height}" width="100%" height="${height}" ` +
    `preserveAspectRatio="none" style="overflow:visible">${inner}</svg>`
  return wrap.firstElementChild as SVGSVGElement
}

export function clear(el: Element): void {
  while (el.firstChild) el.removeChild(el.firstChild)
}

/** 便捷：替换元素全部内容。 */
export function replace(el: Element, ...children: Child[]): void {
  clear(el)
  append(el, children)
}
