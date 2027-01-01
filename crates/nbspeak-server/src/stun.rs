//! 最小 RFC 5389 STUN Binding 响应器（UDP）。

use std::io;
use std::net::{IpAddr, SocketAddr};

pub const STUN_HEADER_LEN: usize = 20;
pub const MAGIC_COOKIE: u32 = 0x2112_A442;
pub const BINDING_REQUEST: u16 = 0x0001;
pub const BINDING_SUCCESS: u16 = 0x0101;
pub const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// 解析客户端请求并构造 Binding Success Response；非法或非 Binding 请求返回 `None`。
pub fn handle_packet(packet: &[u8], source: SocketAddr) -> Option<Vec<u8>> {
    if packet.len() < STUN_HEADER_LEN {
        return None;
    }
    let msg_type = u16::from_be_bytes([packet[0], packet[1]]);
    let msg_len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    let cookie = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    if msg_type != BINDING_REQUEST || cookie != MAGIC_COOKIE {
        return None;
    }
    if msg_len % 4 != 0 || STUN_HEADER_LEN + msg_len != packet.len() {
        return None;
    }
    let transaction_id: [u8; 12] = packet[8..20].try_into().ok()?;
    Some(build_success(&transaction_id, source))
}

fn build_success(transaction_id: &[u8; 12], source: SocketAddr) -> Vec<u8> {
    let attr = xor_mapped_address(source, transaction_id);
    let mut out = Vec::with_capacity(STUN_HEADER_LEN + attr.len());
    out.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
    out.extend_from_slice(&(attr.len() as u16).to_be_bytes());
    out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out.extend_from_slice(transaction_id);
    out.extend_from_slice(&attr);
    out
}

fn xor_mapped_address(source: SocketAddr, transaction_id: &[u8; 12]) -> Vec<u8> {
    let mut value = Vec::new();
    value.push(0); // reserved
    match source.ip() {
        IpAddr::V4(ip) => {
            value.push(0x01);
            value.extend_from_slice(&(source.port() ^ 0x2112).to_be_bytes());
            let octets = ip.octets();
            let mask = MAGIC_COOKIE.to_be_bytes();
            for (byte, mask) in octets.iter().zip(mask) {
                value.push(byte ^ mask);
            }
        }
        IpAddr::V6(ip) => {
            value.push(0x02);
            value.extend_from_slice(&(source.port() ^ 0x2112).to_be_bytes());
            let octets = ip.octets();
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(transaction_id);
            for (byte, mask) in octets.iter().zip(mask) {
                value.push(byte ^ mask);
            }
        }
    }
    let mut attr = Vec::with_capacity(4 + value.len());
    attr.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
    attr.extend_from_slice(&(value.len() as u16).to_be_bytes());
    attr.extend_from_slice(&value);
    attr
}

/// 解码 XOR-MAPPED-ADDRESS 属性值（测试辅助）。
pub fn decode_xor_mapped_address(attr_value: &[u8]) -> Option<SocketAddr> {
    if attr_value.len() < 4 {
        return None;
    }
    let family = attr_value[1];
    let port = u16::from_be_bytes([attr_value[2], attr_value[3]]) ^ 0x2112;
    match family {
        0x01 if attr_value.len() == 8 => {
            let mask = MAGIC_COOKIE.to_be_bytes();
            let mut ip = [0u8; 4];
            for i in 0..4 {
                ip[i] = attr_value[4 + i] ^ mask[i];
            }
            Some(SocketAddr::new(IpAddr::V4(ip.into()), port))
        }
        0x02 if attr_value.len() == 20 => {
            // 调用方只传属性值，无法恢复 transaction id；IPv6 解码由测试按完整包处理。
            None
        }
        _ => None,
    }
}

/// 持续处理 UDP STUN Binding 请求，畸形包直接丢弃，不产生响应。
pub async fn serve(socket: tokio::net::UdpSocket) -> io::Result<()> {
    let mut buf = [0u8; 1500];
    loop {
        let (len, source) = socket.recv_from(&mut buf).await?;
        if let Some(response) = handle_packet(&buf[..len], source) {
            socket.send_to(&response, source).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn binding_request(tx: [u8; 12]) -> Vec<u8> {
        let mut packet = Vec::new();
        packet.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
        packet.extend_from_slice(&0u16.to_be_bytes());
        packet.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        packet.extend_from_slice(&tx);
        packet
    }

    fn parse_response(packet: &[u8]) -> (u16, [u8; 12], u16, SocketAddr) {
        assert!(packet.len() >= STUN_HEADER_LEN);
        let msg_type = u16::from_be_bytes([packet[0], packet[1]]);
        let msg_len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
        let cookie = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
        assert_eq!(cookie, MAGIC_COOKIE);
        assert_eq!(STUN_HEADER_LEN + msg_len, packet.len());
        let tx: [u8; 12] = packet[8..20].try_into().unwrap();
        let attr_type = u16::from_be_bytes([packet[20], packet[21]]);
        assert_eq!(attr_type, ATTR_XOR_MAPPED_ADDRESS);
        let attr_len = u16::from_be_bytes([packet[22], packet[23]]) as usize;
        let value = &packet[24..24 + attr_len];
        let addr = decode_response_addr(value, &tx).unwrap();
        (msg_type, tx, attr_type, addr)
    }

    fn decode_response_addr(value: &[u8], tx: &[u8; 12]) -> Option<SocketAddr> {
        if value.len() < 4 {
            return None;
        }
        let family = value[1];
        let port = u16::from_be_bytes([value[2], value[3]]) ^ 0x2112;
        match family {
            0x01 if value.len() == 8 => {
                let mask = MAGIC_COOKIE.to_be_bytes();
                let mut ip = [0u8; 4];
                for i in 0..4 {
                    ip[i] = value[4 + i] ^ mask[i];
                }
                Some(SocketAddr::new(IpAddr::V4(ip.into()), port))
            }
            0x02 if value.len() == 20 => {
                let mut mask = [0u8; 16];
                mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
                mask[4..].copy_from_slice(tx);
                let mut ip = [0u8; 16];
                for i in 0..16 {
                    ip[i] = value[4 + i] ^ mask[i];
                }
                Some(SocketAddr::new(IpAddr::V6(ip.into()), port))
            }
            _ => None,
        }
    }

    #[test]
    fn handles_valid_ipv4_request() {
        let source: SocketAddr = "192.168.1.20:54321".parse().unwrap();
        let tx = [1u8; 12];
        let resp = handle_packet(&binding_request(tx), source).expect("必须返回响应");
        let (msg_type, resp_tx, attr_type, addr) = parse_response(&resp);
        assert_eq!(msg_type, BINDING_SUCCESS);
        assert_eq!(resp_tx, tx);
        assert_eq!(attr_type, ATTR_XOR_MAPPED_ADDRESS);
        assert_eq!(addr, source);
        assert_eq!(decode_xor_mapped_address(&resp[24..]), Some(source));
    }

    #[test]
    fn handles_valid_ipv6_request() {
        let source: SocketAddr = "[2001:db8::1]:40000".parse().unwrap();
        let tx = [7u8; 12];
        let resp = handle_packet(&binding_request(tx), source).expect("必须返回响应");
        let (msg_type, resp_tx, _, addr) = parse_response(&resp);
        assert_eq!(msg_type, BINDING_SUCCESS);
        assert_eq!(resp_tx, tx);
        assert_eq!(addr, source);
    }

    #[test]
    fn ignores_malformed_packets() {
        let source: SocketAddr = "127.0.0.1:3478".parse().unwrap();
        let valid = binding_request([9u8; 12]);
        // 过短
        assert!(handle_packet(&[], source).is_none());
        assert!(handle_packet(&valid[..19], source).is_none());
        // 非 Binding 请求类型
        let mut wrong_type = valid.clone();
        wrong_type[0..2].copy_from_slice(&0x0002u16.to_be_bytes());
        assert!(handle_packet(&wrong_type, source).is_none());
        // magic cookie 错误
        let mut wrong_cookie = valid.clone();
        wrong_cookie[4] ^= 0xff;
        assert!(handle_packet(&wrong_cookie, source).is_none());
        // length 与缓冲区不符
        let mut bad_len = valid.clone();
        bad_len[2..4].copy_from_slice(&4u16.to_be_bytes());
        assert!(handle_packet(&bad_len, source).is_none());
        let mut trailing = valid;
        trailing.push(0);
        assert!(handle_packet(&trailing, source).is_none());
        // 非 4 字节对齐 length
        let mut unaligned = binding_request([3u8; 12]);
        unaligned[2..4].copy_from_slice(&2u16.to_be_bytes());
        unaligned.extend_from_slice(&[0, 0]);
        assert!(handle_packet(&unaligned, source).is_none());
    }

    #[tokio::test]
    async fn udp_server_returns_mapped_address_and_drops_malformed() {
        let server = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = serve(server).await;
        });

        let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client.local_addr().unwrap();
        let tx = *b"nbspeak-test";
        let request = binding_request(tx);
        client.send_to(&request, server_addr).await.unwrap();

        let mut buf = [0u8; 256];
        let (len, from) = tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut buf))
            .await
            .expect("STUN 响应超时")
            .unwrap();
        assert_eq!(from, server_addr);
        let (msg_type, resp_tx, attr_type, addr) = parse_response(&buf[..len]);
        assert_eq!(msg_type, BINDING_SUCCESS);
        assert_eq!(resp_tx, tx);
        assert_eq!(attr_type, ATTR_XOR_MAPPED_ADDRESS);
        assert_eq!(addr, client_addr);

        // 畸形包不响应也不使服务崩溃
        for bad in [&b"short"[..], &[0u8; 20][..]] {
            client.send_to(bad, server_addr).await.unwrap();
        }
        let result = tokio::time::timeout(Duration::from_millis(150), client.recv_from(&mut buf)).await;
        assert!(result.is_err(), "畸形包不应得到响应");

        // 服务仍能处理后续合法请求
        client.send_to(&request, server_addr).await.unwrap();
        let (len, _) = tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut buf))
            .await
            .expect("服务在畸形包后仍应存活")
            .unwrap();
        let (_, _, _, addr) = parse_response(&buf[..len]);
        assert_eq!(addr, client_addr);
    }
}
