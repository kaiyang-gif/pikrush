use igd_next::aio::tokio as igd_tokio;
use igd_next::{PortMappingProtocol, SearchOptions};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::Notify;
use tracing::{info, warn};

const UPNP_LEASE_SECS: u32 = 3600;
const UPNP_RENEW_INTERVAL_SECS: u64 = 1500;
const UPNP_DESCRIPTION_TCP: &str = "PikRush BT TCP";
const UPNP_DESCRIPTION_UDP: &str = "PikRush BT UDP";

#[derive(Debug, Clone)]
pub struct UpnpSnapshot {
    pub mapped: bool,
    pub status: String,
    pub port: u16,
}

/// Optional non-blocking UPnP/IGD port mapper for the local `aria2c` BT listening port.
/// Never blocks engine startup or task submission; silently degrades on CGNAT or routers without UPnP.
pub struct UpnpPortMapper {
    state: Arc<RwLock<UpnpSnapshot>>,
    cancel_flag: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    mapped_gateway: Arc<tokio::sync::Mutex<Option<(igd_next::aio::Gateway<igd_tokio::Tokio>, u16)>>>,
}

impl UpnpPortMapper {
    pub fn disabled(port: u16) -> Self {
        Self {
            state: Arc::new(RwLock::new(UpnpSnapshot {
                mapped: false,
                status: "已关闭".to_string(),
                port,
            })),
            cancel_flag: Arc::new(AtomicBool::new(true)),
            cancel_notify: Arc::new(Notify::new()),
            mapped_gateway: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Starts asynchronous background UPnP discovery & TCP/UDP mapping for `port`.
    /// Returns immediately so aria2c startup and task launches are never delayed.
    pub fn spawn(port: u16) -> Self {
        let state = Arc::new(RwLock::new(UpnpSnapshot {
            mapped: false,
            status: format!("正在探测路由器 UPnP（端口 {port}）..."),
            port,
        }));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());
        let mapped_gateway = Arc::new(tokio::sync::Mutex::new(None));

        let state_bg = state.clone();
        let flag_bg = cancel_flag.clone();
        let notify_bg = cancel_notify.clone();
        let gw_bg = mapped_gateway.clone();

        tokio::spawn(async move {
            let mut opts = SearchOptions::default();
            opts.timeout = Some(Duration::from_secs(4));
            opts.single_search_timeout = Some(Duration::from_secs(2));

            let gateway = match igd_tokio::search_gateway(opts).await {
                Ok(gw) => gw,
                Err(err) => {
                    info!(port, err = %err, "UPnP gateway discovery unavailable; silently continuing");
                    if let Ok(mut guard) = state_bg.write() {
                        guard.mapped = false;
                        guard.status = "UPnP 未生效 / 可能处于内网（已静默降级）".to_string();
                    }
                    return;
                }
            };

            if flag_bg.load(Ordering::Relaxed) {
                return;
            }

            let Some(local_ip) = resolve_local_ip_for_gateway(gateway.addr) else {
                warn!(port, gw = %gateway.addr, "UPnP could not resolve local LAN IP; silently degrading");
                if let Ok(mut guard) = state_bg.write() {
                    guard.mapped = false;
                    guard.status = "UPnP 未生效 / 可能处于内网（已静默降级）".to_string();
                }
                return;
            };

            let local_addr = SocketAddr::new(local_ip, port);
            let tcp_ok = try_map_protocol(&gateway, PortMappingProtocol::TCP, port, local_addr, UPNP_DESCRIPTION_TCP).await;
            let udp_ok = try_map_protocol(&gateway, PortMappingProtocol::UDP, port, local_addr, UPNP_DESCRIPTION_UDP).await;

            if !tcp_ok && !udp_ok {
                info!(port, gw = %gateway.addr, "UPnP port mapping rejected by router; silently degrading");
                if let Ok(mut guard) = state_bg.write() {
                    guard.mapped = false;
                    guard.status = "UPnP 未生效 / 可能处于内网（已静默降级）".to_string();
                }
                return;
            }

            let external_ip = tokio::time::timeout(Duration::from_secs(2), gateway.get_external_ip())
                .await
                .ok()
                .and_then(|r| r.ok());
            let proto_label = match (tcp_ok, udp_ok) {
                (true, true) => "TCP/UDP",
                (true, false) => "TCP",
                (false, true) => "UDP",
                (false, false) => "",
            };
            let status_text = if let Some(ext) = external_ip {
                if is_private_or_cgnat_ip(ext) {
                    format!("已映射 {proto_label} 端口 {port}（检测到上级可能为运营商内网 CGNAT）")
                } else {
                    format!("已生效（{proto_label} 端口 {port} 已映射）")
                }
            } else {
                format!("已生效（{proto_label} 端口 {port} 已映射）")
            };

            info!(
                port,
                tcp = tcp_ok,
                udp = udp_ok,
                gw = %gateway.addr,
                external_ip = ?external_ip,
                "UPnP port mapping active for local aria2"
            );

            if let Ok(mut guard) = state_bg.write() {
                guard.mapped = true;
                guard.status = status_text;
            }
            *gw_bg.lock().await = Some((gateway.clone(), port));

            // Background periodic lease renewal until engine stops
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(UPNP_RENEW_INTERVAL_SECS)) => {
                        if flag_bg.load(Ordering::Relaxed) {
                            break;
                        }
                        if tcp_ok {
                            let _ = try_map_protocol(&gateway, PortMappingProtocol::TCP, port, local_addr, UPNP_DESCRIPTION_TCP).await;
                        }
                        if udp_ok {
                            let _ = try_map_protocol(&gateway, PortMappingProtocol::UDP, port, local_addr, UPNP_DESCRIPTION_UDP).await;
                        }
                    }
                    _ = notify_bg.notified() => {
                        break;
                    }
                }
            }
        });

        Self {
            state,
            cancel_flag,
            cancel_notify,
            mapped_gateway,
        }
    }

    pub fn snapshot(&self) -> UpnpSnapshot {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Stops periodic renewal and best-effort removes previously registered TCP/UDP mappings.
    pub async fn stop(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        self.cancel_notify.notify_waiters();
        let taken = self.mapped_gateway.lock().await.take();
        if let Some((gw, port)) = taken {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                gw.remove_port(PortMappingProtocol::TCP, port),
            )
            .await;
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                gw.remove_port(PortMappingProtocol::UDP, port),
            )
            .await;
        }
    }
}

async fn try_map_protocol(
    gateway: &igd_next::aio::Gateway<igd_tokio::Tokio>,
    protocol: PortMappingProtocol,
    port: u16,
    local_addr: SocketAddr,
    desc: &str,
) -> bool {
    match tokio::time::timeout(
        Duration::from_secs(3),
        gateway.add_port(protocol, port, local_addr, UPNP_LEASE_SECS, desc),
    )
    .await
    {
        Ok(Ok(())) => true,
        Ok(Err(_)) => {
            // Some consumer routers reject non-zero lease duration; retry once with permanent lease (0).
            matches!(
                tokio::time::timeout(
                    Duration::from_secs(3),
                    gateway.add_port(protocol, port, local_addr, 0, desc),
                )
                .await,
                Ok(Ok(()))
            )
        }
        Err(_) => false,
    }
}

fn resolve_local_ip_for_gateway(gateway_addr: SocketAddr) -> Option<IpAddr> {
    let bind_addr = match gateway_addr {
        SocketAddr::V4(_) => "0.0.0.0:0",
        SocketAddr::V6(_) => "[::]:0",
    };
    let sock = UdpSocket::bind(bind_addr).ok()?;
    sock.connect(gateway_addr).ok()?;
    let ip = sock.local_addr().ok()?.ip();
    if ip.is_unspecified() || ip.is_loopback() {
        None
    } else {
        Some(ip)
    }
}

fn is_private_or_cgnat_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_or_cgnat_v4(v4),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
    }
}

fn is_private_or_cgnat_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || (o[0] == 100 && (64..=127).contains(&o[1])) // RFC 6598 CGNAT 100.64.0.0/10
}
