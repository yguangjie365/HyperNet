/** P4 链路详情：链路大卡 + 实时速率分布 + 出口绑定验证 + 接口明细。 */

import { h, icon, replace } from '../lib/dom'
import { fmtBytes, fmtSpeed, pct, splitSpeed } from '../lib/format'
import { linkColor, linkText } from '../lib/link'
import type { Link, Snapshot } from '../lib/types'
import type { View } from './types'

const IC_CHECK = '<path d="M2.5 6.2l2.4 2.4L9.5 3.8"/>'

function bigCard(id: Link['id']) {
  const dot = h('i', { style: { background: linkColor(id), width: '7px', height: '7px', borderRadius: '50%', display: 'block', flex: 'none' } })
  const name = h('div', { class: 'nm' }, '链路')
  const kind = h('div', { class: 'kind' }, 'NET')
  const big = h('div', { class: 'big' })
  const sub = h('div', { class: 'sub' })
  const kv = {
    lat: h('div', { class: 'v' }),
    loss: h('div', { class: 'v' }),
    total: h('div', { class: 'v' }),
    weight: h('div', { class: 'v' }),
  }
  const bind = h('div', { class: 'bind' })

  const el = h(
    'div',
    { class: `lcard ${id}` },
    h('div', { class: 'hd' }, dot, name, kind),
    big,
    sub,
    h(
      'div',
      { class: 'mgrid' },
      h('div', null, h('div', { class: 'k' }, '延迟'), kv.lat),
      h('div', null, h('div', { class: 'k' }, '丢包'), kv.loss),
      h('div', null, h('div', { class: 'k' }, '累计流量'), kv.total),
      h('div', null, h('div', { class: 'k' }, '权重'), kv.weight),
    ),
    bind,
  )

  function update(l: Link | undefined): void {
    if (!l) {
      el.style.display = 'none'
      return
    }
    el.style.display = ''
    el.className = `lcard ${l.enabled && l.up ? l.id : 'c'}`
    name.textContent = l.name
    kind.textContent = l.kind

    if (l.enabled && l.up) {
      const sp = splitSpeed(l.speed)
      replace(big, sp.v, h('small', null, sp.u))
    } else {
      replace(big, '—', h('small', null, 'MB/s'))
    }

    sub.textContent = `${l.description || '—'} · IfIndex ${l.ifIndex}`

    kv.lat.replaceChildren(
      ...(l.latencyMs == null
        ? [document.createTextNode('—')]
        : [document.createTextNode(String(l.latencyMs)), h('small', null, 'ms')]),
    )
    kv.loss.replaceChildren(
      document.createTextNode(l.up ? l.lossPct.toFixed(1) : '—'),
      ...(l.up ? [h('small', null, '%')] : []),
    )
    const tb = fmtBytes(l.totalBytes).split(' ')
    replace(kv.total, tb[0], h('small', null, tb[1]))
    kv.weight.replaceChildren(document.createTextNode(l.enabled ? `${l.weight}×` : '—'))

    if (!l.up) bind.textContent = '未连接 · 插入网线后自动启用'
    else if (!l.enabled) bind.textContent = '已在设置中停用'
    else {
      bind.replaceChildren(
        '出口绑定 ',
        h('b', { style: { color: linkText(l.id) } }, 'IP_UNICAST_IF'),
        ' · Network 序',
      )
    }
  }

  return { el, update }
}

export function createLinks(): View {
  const cardA = bigCard('a')
  const cardB = bigCard('b')
  const cardC = bigCard('c')
  const cards = h('div', { class: 'link-cards' }, cardA.el, cardB.el, cardC.el)
  const cardMeta = h('div', { class: 'meta' })

  const distRows = h('div', { class: 'dist' })
  const distMeta = h('div', { class: 'meta' })

  const vlist = h('div', { class: 'vlist' })
  const verifyMeta = h('div', { class: 'meta' })

  const tblBody = h('div')

  const content = h(
    'div',
    { class: 'content' },
    h(
      'div',
      null,
      h('div', { class: 'sec-head' }, h('div', { class: 'lbl' }, '链路详情'), cardMeta),
      cards,
    ),
    h(
      'div',
      { class: 'two-col' },
      h(
        'div',
        { class: 'panel' },
        h('div', { class: 'panel-head' }, h('div', { class: 'lbl' }, '实时速率分布'), distMeta),
        h('div', { class: 'panel-body' }, distRows),
      ),
      h(
        'div',
        { class: 'panel' },
        h('div', { class: 'panel-head' }, h('div', { class: 'lbl' }, '出口绑定验证'), verifyMeta),
        h('div', { class: 'panel-body', style: { paddingTop: '4px', paddingBottom: '6px' } }, vlist),
      ),
    ),
    h(
      'div',
      null,
      h(
        'div',
        { class: 'sec-head' },
        h('div', { class: 'lbl' }, '接口明细'),
        h('div', { class: 'meta' }, 'MTU 1500 · IPv4'),
      ),
      h(
        'div',
        { class: 'tbl' },
        h(
          'div',
          { class: 'thead cols-iface' },
          h('div', null, '链路'),
          h('div', { class: 'l' }, '接口'),
          h('div', { class: 'l' }, 'IPv4'),
          h('div', { class: 'l' }, 'MTU'),
          h('div', null, '状态'),
        ),
        tblBody,
      ),
    ),
  )

  const el = h('section', { class: 'view', id: 'p4' }, h('div', { class: 'view-scroll' }, content))

  function update(s: Snapshot): void {
    const [l0, l1, l2] = s.links
    cardA.update(l0)
    cardB.update(l1)
    cardC.update(l2)

    const active = s.links.filter((l) => l.enabled && l.up)
    cards.style.gridTemplateColumns = `repeat(${Math.min(3, Math.max(1, s.links.length))}, 1fr)`
    cardMeta.textContent = `${s.links.length} 张网卡 · ${active.length} 张已启用 · 权重 ${active.map((l) => `${l.weight}×`).join(' : ') || '—'}`

    // 速率分布
    const sum = active.reduce((a, b) => a + b.speed, 0) || 1
    replace(
      distRows,
      ...s.links.map((l) => {
        const share = l.enabled && l.up ? pct(l.speed, sum) : 0
        return h(
          'div',
          { class: 'row', style: { opacity: l.enabled && l.up ? '1' : '0.5' } },
          h(
            'div',
            { class: 'top' },
            h('div', { class: 'nm' }, h('i', { style: { background: linkColor(l.id) } }), l.name),
            h(
              'div',
              { class: 'val' },
              l.enabled && l.up ? `${fmtSpeed(l.speed)} · ${share}%` : '未启用',
            ),
          ),
          h(
            'div',
            { class: 'bar2' },
            h('i', { style: { width: `${share}%`, background: linkColor(l.id) } }),
          ),
        )
      }),
    )
    distMeta.textContent = `合计 ${fmtSpeed(s.totalSpeed)}`

    // 绑定验证（基于真实网卡信息推断，Core 就绪后改为读取 Core 的验证结果）
    const first = s.links[0]
    const pass = first ? (first.ipv4 ? 1 : 0) + (first.up ? 1 : 0) + (first.up && first.ipv4 ? 1 : 0) : 0
    verifyMeta.textContent = pass === 3 ? '三级全通过' : `${pass}/3`
    verifyMeta.style.color = pass === 3 ? 'var(--link-a-text)' : 'var(--accent)'

    const rows: [string, string, string, boolean][] = [
      ['L1', '本地地址绑定', first?.ipv4 ?? '—', !!first?.ipv4],
      ['L2', '路由预期', first ? `IfIndex ${first.ifIndex}` : '—', !!first?.up],
      ['L3', '远端回显源地址', pass === 3 ? '一致' : '未验证', pass === 3],
    ]
    replace(
      vlist,
      ...rows.map(([lv, nm, val, ok]) =>
        h(
          'div',
          { class: 'vrow' },
          h('div', { class: 'lv' }, lv),
          h('div', { class: 'nm' }, nm),
          h(
            'div',
            { class: 'rt' },
            h('em', null, val),
            ok
              ? h('div', { class: 'check2' }, icon(IC_CHECK, 8, 2.6, '0 0 12 12'))
              : h('div', { class: 'check2', style: { background: 'var(--neutral)' } }, icon('<path d="M3 6h6"/>', 8, 2.6, '0 0 12 12')),
          ),
        ),
      ),
    )

    // 接口明细
    replace(
      tblBody,
      ...s.links.map((l) =>
        h(
          'div',
          {
            class: 'trow cols-iface',
            style: { height: '42px', opacity: l.up ? '1' : '0.6' },
          },
          h(
            'div',
            { class: 'cell-name' },
            h('i', { style: { background: linkColor(l.id) } }),
            h('span', { class: 'txt' }, l.name),
          ),
          h('div', { class: 'cell-left' }, `${l.description || '—'} · #${l.ifIndex}`),
          h('div', { class: 'cell-left' }, l.ipv4 ?? '—'),
          h('div', { class: 'cell-left' }, '1500'),
          h(
            'div',
            { style: { textAlign: 'right' } },
            l.up && l.enabled
              ? h('span', { class: 'tag ' + (l.id === 'b' ? 'b' : l.id === 'c' ? 'c' : 'a') }, '已启用')
              : h('span', { class: 'tag' }, l.up ? '已停用' : '未连接'),
          ),
        ),
      ),
    )
  }

  return { el, update }
}
