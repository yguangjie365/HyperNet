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
  // v4.58 UX：IfIndex 是Windows 网络接口索引，普通用户无需理解，放进 title。
  const sub = h('div', {
    class: 'sub',
    title: 'IfIndex 是 Windows 给每张网卡分配的内部编号，用于把下载流精确绑定到这块网卡。',
  })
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
    // v4.58 UX：真实客户端没有主动 RTT/丢包探测，"—"表示无实测数据，
    // 不是加载失败或 Bug。把原因放进 title，正文保持简洁（术语渐进披露）。
    const probeTip = l.latencyMs == null
      ? '当前数据面不做主动延迟/丢包探测，"—" 表示无实测数据，并非加载失败'
      : '来自客户端实测的 RTT / 丢包统计'
    kv.lat.title = probeTip
    kv.loss.title = probeTip
    // M-11：真实客户端无 RTT/丢包探测（latencyMs=null），不得把 lossPct=0
    // 冒充"实测 0% 丢包"。无探测数据时与延迟一致显示"—"。
    const hasProbe = l.latencyMs != null
    kv.loss.replaceChildren(
      document.createTextNode(l.up && hasProbe ? l.lossPct.toFixed(1) : '—'),
      ...(l.up && hasProbe ? [h('small', null, '%')] : []),
    )
    const tb = fmtBytes(l.totalBytes).split(' ')
    replace(kv.total, tb[0], h('small', null, tb[1]))
    // v4.56 R-05：权重由 Core 自动调度，本地 l.weight 未生效，不能展示为已生效值。
    kv.weight.replaceChildren(document.createTextNode(l.enabled ? '自动' : '—'))

    if (!l.up) bind.textContent = '未连接 · 插入网线后自动启用'
    else if (!l.enabled) bind.textContent = '已在设置中停用'
    else {
      bind.replaceChildren(
        '出口绑定 ',
        h(
          'b',
          {
            style: { color: linkText(l.id) },
            title: 'Windows Socket 选项：把该链路的流量绑定到指定网卡的 IPv4 地址，防止多网卡场景下走错出口。',
          },
          'IP_UNICAST_IF',
        ),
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
  const cardMeta = h('div', {
    class: 'meta',
    title: 'SWRR（Smooth Weighted Round-Robin）：Core 按各链路实时容量自动分配下载份额，无需手动设置权重。',
  })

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
      h('div', { class: 'sec-head' }, h('div', { class: 'lbl-cn' }, '链路详情'), cardMeta),
      cards,
    ),
    h(
      'div',
      { class: 'two-col' },
      h(
        'div',
        { class: 'panel' },
        h('div', { class: 'panel-head' }, h('div', { class: 'lbl-cn' }, '实时速率分布'), distMeta),
        h('div', { class: 'panel-body' }, distRows),
      ),
      h(
        'div',
        { class: 'panel' },
        h('div', { class: 'panel-head' }, h('div', { class: 'lbl-cn' }, '出口绑定验证'), verifyMeta),
        h('div', { class: 'panel-body', style: { paddingTop: '4px', paddingBottom: '6px' } }, vlist),
      ),
    ),
    h(
      'div',
      null,
      h(
        'div',
        { class: 'sec-head' },
        h('div', { class: 'lbl-cn' }, '接口明细'),
        h('div', { class: 'meta' }, 'IPv4 · MTU 来自系统网卡'),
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
    cardMeta.textContent = `${s.links.length} 张网卡 · ${active.length} 张已启用 · 自动权重（SWRR）`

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

    // 出口绑定验证：L1/L2 可由本机网卡信息证实；L3 需要对端回显服务，
    // 当前未提供主动探测，如实标注「未验证」，绝不用推断值冒充通过。
    const first = s.links[0]
    const bindL1 = !!first?.ipv4
    const bindL2 = !!first?.up
    const confirmed = Number(bindL1) + Number(bindL2)
    verifyMeta.textContent = `本机可证实 ${confirmed}/2 · L3 需对端回显`
    verifyMeta.style.color = confirmed === 2 ? 'var(--link-a-text)' : 'var(--accent)'

    const rows: [string, string, string, boolean][] = [
      ['L1', '本地地址绑定', first?.ipv4 ?? '—', bindL1],
      ['L2', '出口路由 IfIndex', first ? `IfIndex ${first.ifIndex}` : '—', bindL2],
      ['L3', '远端回显源地址', '未验证（无对端探测）', false],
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
          h('div', { class: 'cell-left' }, l.mtu > 0 ? String(l.mtu) : '—'),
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
