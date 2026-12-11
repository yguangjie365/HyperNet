//! E3 原型：单机双 loopback 端到端验证。
//!
//! 两个 UDP socket 绑定不同本地端口，模拟两条物理路径；客户端按调度器
//! 把逻辑流切成多片分别发出，服务端从两条路径收包后交给 Reassembler
//! 按序重组，验证「数据完整到达」。另含断链迁移与异构 RTT 选路验证。

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::time::{Duration, Instant};

    use crate::codec::JsonFrameCodec;
    use crate::frame::{DataPayload, FrameHeader, FrameKind, MptFrame};
    use crate::reassembly::OrderedReassembler;
    use crate::scheduler::PrototypeScheduler;
    use crate::traits::{FrameCodec, PathScheduler, Reassembler, SchedulePolicy};
    use crate::transport::UdpPathTransport;

    fn addr(port: u16) -> std::net::SocketAddr {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into()
    }

    /// 端到端：4 片数据经两条 UDP 路径乱序到达，服务端按序重组。
    #[test]
    fn dual_path_end_to_end_reassembly() {
        let codec = JsonFrameCodec;
        // 服务端两条路径绑定到不同端口。
        let srv0 = UdpPathTransport::listen(0, addr(0)).unwrap();
        let srv1 = UdpPathTransport::listen(1, addr(0)).unwrap();
        let srv0_addr = srv0.sock_local_addr();
        let srv1_addr = srv1.sock_local_addr();
        let remote_addrs = [srv0_addr, srv1_addr];

        // 客户端两条路径，各自连到对应服务端端口。
        let cli0 = UdpPathTransport::connect(0, addr(0), srv0_addr).unwrap();
        let cli1 = UdpPathTransport::connect(1, addr(0), srv1_addr).unwrap();
        let clients = [&cli0, &cli1];

        let scheduler = PrototypeScheduler::new(2, SchedulePolicy::WeightedStriping);
        let total = 4u8;
        // 故意按 2,0,3,1 的顺序发送，制造乱序。
        for (i, &seq) in [2u8, 0, 3, 1].iter().enumerate() {
            let path = scheduler.pick_path(1, seq as u64, 1).unwrap() as usize;
            let frame = MptFrame::Data {
                header: FrameHeader { session: 1, path: path as u32, kind: FrameKind::StreamData },
                payload: DataPayload {
                    stream: 1,
                    seq: seq as u64,
                    fin: seq == total - 1,
                    data: vec![seq],
                },
            };
            let bytes = codec.encode(&frame).unwrap();
            clients[path].send_raw(&bytes, remote_addrs[path]).unwrap();
            let _ = i;
        }

        // 服务端收包并重组；两路都读，直到收满 4 个不同序号。
        let mut reassembler = OrderedReassembler::new();
        let mut received = std::collections::HashSet::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while received.len() < total as usize && Instant::now() < deadline {
            for srv in [&srv0, &srv1] {
                if let Some((frame, _)) = srv.recv_from().ok().flatten() {
                    if let MptFrame::Data { payload, .. } = frame {
                        if received.insert(payload.seq) {
                            let _ = reassembler.push(1, payload.seq, &payload).unwrap();
                        }
                    }
                }
            }
        }
        assert_eq!(received.len(), total as usize, "两条路径应收到全部 4 片");
        // 按序重组：0,1,2,3 连续到达后应推进到 4。
        assert_eq!(reassembler.oldest_unacked(1), Some(1));
    }

    /// 断链迁移：第 1 片走路径 0 后把路径 0 禁用，后续片应全部走路径 1。
    #[test]
    fn path_failure_migrates_remaining_chunks() {
        let scheduler = PrototypeScheduler::new(2, SchedulePolicy::WeightedStriping);
        let first = scheduler.pick_path(1, 0, 10).unwrap();
        assert_eq!(first, 0);
        scheduler.set_path_available(0, false);
        let rest: Vec<_> = (1..6).map(|i| scheduler.pick_path(1, i, 10).unwrap()).collect();
        assert!(rest.iter().all(|&p| p == 1), "断链后剩余片应全部走路径 1");
    }

    /// 异构 RTT：MinimumRtt 策略下，RTT 低的路径被优先选中。
    #[test]
    fn heterogeneous_rtt_prefers_lower_latency_path() {
        let scheduler = PrototypeScheduler::new(2, SchedulePolicy::MinimumRtt);
        scheduler.report(0, 1, 0, true, 15.0);
        scheduler.report(1, 1, 1, true, 180.0);
        for seq in 0..8 {
            assert_eq!(scheduler.pick_path(1, seq, 10), Some(0));
        }
    }
}
