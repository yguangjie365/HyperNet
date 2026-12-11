//! E3 原型：真实 QUIC 端到端验证。
//!
//! 服务端接受两条 QUIC 连接（模拟两条物理路径），每条连接独立任务处理，
//! 收到的分片统一交给共享 Reassembler 重组。验证真实 QUIC 加密/可靠传输
//! + 多路径聚合 + 重组。不验证 RFC 10069 单连接多路径（quinn 尚不支持）。

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use crate::codec::JsonFrameCodec;
    use crate::frame::MptFrame;
    use crate::quic::{client_endpoint, data_frame, recv_frame, send_frame, server_endpoint};
    use crate::reassembly::OrderedReassembler;
    use crate::traits::{FrameCodec, Reassembler};

    fn addr(port: u16) -> SocketAddr {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into()
    }

    #[tokio::test]
    async fn quic_two_paths_reassemble() {
        let (srv_ep, cert_der) = server_endpoint(addr(0)).unwrap();
        let srv_addr = srv_ep.local_addr().unwrap();

        let shared: Arc<(Mutex<OrderedReassembler>, Mutex<usize>)> =
            Arc::new((Mutex::new(OrderedReassembler::new()), Mutex::new(0)));
        let accepted = Arc::new(Mutex::new(0usize));

        // 服务端主任务持续 accept；每条连接 spawn 独立任务处理 stream。
        // 关键：主任务不能阻塞读 stream，否则后续连接无法完成握手。
        let server = tokio::spawn({
            let shared = shared.clone();
            let accepted = accepted.clone();
            async move {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
                while tokio::time::Instant::now() < deadline {
                    match tokio::time::timeout_at(deadline, srv_ep.accept()).await {
                        Ok(Some(incoming)) => {
                            let shared = shared.clone();
                            let accepted = accepted.clone();
                            tokio::spawn(async move {
                                let conn = match incoming.await {
                                    Ok(c) => c,
                                    Err(e) => { eprintln!("QUIC accept 失败: {e}"); return; }
                                };
                                *accepted.lock().unwrap() += 1;
                                let codec = JsonFrameCodec;
                                for _ in 0..2 {
                                    if let Ok(stream) = conn.accept_uni().await {
                                        let mut stream = stream;
                                        if let Ok(MptFrame::Data { payload, .. }) =
                                            recv_frame(&mut stream, &codec).await
                                        {
                                            let _ = shared.0.lock().unwrap()
                                                .push(1, payload.seq, &payload);
                                            *shared.1.lock().unwrap() += 1;
                                        }
                                    }
                                }
                            });
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
            }
        });

        let cli_ep0 = client_endpoint(addr(0), &cert_der).unwrap();
        let cli_ep1 = client_endpoint(addr(0), &cert_der).unwrap();
        let codec = JsonFrameCodec;
        let c0 = cli_ep0.connect(srv_addr, "localhost").unwrap().await.unwrap();
        let c1 = cli_ep1.connect(srv_addr, "localhost").unwrap().await.unwrap();

        // 乱序：连接0 发 2、0；连接1 发 3、1。
        send_frame(&c0, &codec, &data_frame(1, 0, 1, 2, vec![2])).await.unwrap();
        send_frame(&c0, &codec, &data_frame(1, 0, 1, 0, vec![0])).await.unwrap();
        send_frame(&c1, &codec, &data_frame(1, 1, 1, 3, vec![3])).await.unwrap();
        send_frame(&c1, &codec, &data_frame(1, 1, 1, 1, vec![1])).await.unwrap();

        let wait_until = tokio::time::Instant::now() + Duration::from_secs(5);
        while *shared.1.lock().unwrap() < 4 && tokio::time::Instant::now() < wait_until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        c0.close(0u32.into(), b"done");
        c1.close(0u32.into(), b"done");
        server.abort();

        assert_eq!(*shared.1.lock().unwrap(), 4, "两条 QUIC 路径应收到全部 4 片");
        assert_eq!(*accepted.lock().unwrap(), 2, "应建立 2 条 QUIC 连接");
        assert_eq!(shared.0.lock().unwrap().oldest_unacked(1), Some(1));
    }

    #[tokio::test]
    async fn quic_handshake_and_single_frame() {
        let (srv_ep, cert_der) = server_endpoint(addr(0)).unwrap();
        let srv_addr = srv_ep.local_addr().unwrap();
        let codec = JsonFrameCodec;
        let server = tokio::spawn(async move {
            let incoming = srv_ep.accept().await.unwrap();
            let conn = incoming.await.unwrap();
            let mut stream = conn.accept_uni().await.unwrap();
            recv_frame(&mut stream, &codec).await.unwrap()
        });
        let cli = client_endpoint(addr(0), &cert_der).unwrap();
        let conn = cli.connect(srv_addr, "localhost").unwrap().await.unwrap();
        send_frame(&conn, &codec, &data_frame(9, 0, 1, 0, b"quic".to_vec())).await.unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        match frame {
            MptFrame::Data { header, payload } => {
                assert_eq!(header.session, 9);
                assert_eq!(payload.data, b"quic");
            }
            _ => panic!("期望 Data 帧"),
        }
    }
}
