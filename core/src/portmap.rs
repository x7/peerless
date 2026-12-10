use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use tokio::net::UdpSocket;
use tokio_util::sync::CancellationToken;
use url::Url;

const PMP_PORT: u16 = 5351;
const LEASE: u32 = 3600;
const UDP: u8 = 1;
const TCP: u8 = 2;

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Forward {
    #[default]
    Off,
    Trying,
    Open { method: &'static str, external: Option<IpAddr> },
    Failed(String),
}

#[derive(Debug, Clone)]
struct Igd {
    control: Url,
    service: String,
    local: Ipv4Addr,
}

#[derive(Debug, Clone)]
enum Mapping {
    Pmp(SocketAddr),
    Upnp(Igd),
}

#[derive(Debug)]
struct Fault(u32);

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "The router refused to open the port (UPnP error {})", self.0)
    }
}

impl std::error::Error for Fault {}

pub struct PortMap {
    port: u16,
    http: reqwest::Client,
    gateway: Option<SocketAddr>,
    ssdp: SocketAddr,
    state: Mutex<Forward>,
    mapping: Mutex<Option<Mapping>>,
    token: CancellationToken,
}

impl PortMap {
    pub fn new(port: u16, http: reqwest::Client) -> PortMap {
        let gateway = default_gateway().map(|ip| SocketAddr::new(IpAddr::V4(ip), PMP_PORT));

        PortMap::with_targets(port, http, gateway, SocketAddr::from(([239, 255, 255, 250], 1900)))
    }

    fn with_targets(port: u16, http: reqwest::Client, gateway: Option<SocketAddr>, ssdp: SocketAddr) -> PortMap {
        PortMap { port, http, gateway, ssdp, state: Mutex::new(Forward::Trying), mapping: Mutex::new(None), token: CancellationToken::new() }
    }

    pub fn state(&self) -> Forward {
        self.state.lock().unwrap().clone()
    }

    pub async fn run(&self) {
        loop {
            let (state, wait) = match self.attempt().await {
                Ok(r) => r,
                Err(e) => (Forward::Failed(e.to_string()), Duration::from_secs(300)),
            };
            *self.state.lock().unwrap() = state;
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.token.cancelled() => return,
            }
        }
    }

    async fn attempt(&self) -> Result<(Forward, Duration)> {
        let pmp = match self.try_pmp().await {
            Ok(r) => return Ok(r),
            Err(e) => e,
        };
        let upnp = match self.try_upnp().await {
            Ok(r) => return Ok(r),
            Err(e) => e,
        };
        if blocked(&pmp) || blocked(&upnp) {
            bail!("A firewall or VPN is blocking the router");
        }

        Err(upnp)
    }

    async fn try_pmp(&self) -> Result<(Forward, Duration)> {
        let gw = self.gateway.ok_or_else(|| anyhow!("no default gateway"))?;
        let external = pmp_external(gw).await?;
        let mut life = LEASE * 2;
        for proto in [TCP, UDP] {
            let (port, granted) = pmp_map(gw, proto, self.port, LEASE * 2).await?;
            life = life.min(granted);
            if port != self.port {
                pmp_unmap(gw, self.port).await;
                bail!("The router offered port {port} instead of {}", self.port);
            }
        }

        *self.mapping.lock().unwrap() = Some(Mapping::Pmp(gw));
        let renew = Duration::from_secs((life as u64 / 2).max(60));

        Ok((Forward::Open { method: "NAT-PMP", external: Some(IpAddr::V4(external)) }, renew))
    }

    async fn try_upnp(&self) -> Result<(Forward, Duration)> {
        let location = ssdp_search(self.ssdp).await?;
        let igd = describe(&self.http, &location).await?;
        for proto in ["TCP", "UDP"] {
            add_mapping(&self.http, &igd, proto, self.port).await?;
        }

        let reply = soap(&self.http, &igd, "GetExternalIPAddress", &[]).await.ok();
        let external = reply.as_deref().and_then(|r| tag(r, "NewExternalIPAddress")).and_then(|ip| ip.parse().ok());
        *self.mapping.lock().unwrap() = Some(Mapping::Upnp(igd));

        Ok((Forward::Open { method: "UPnP", external }, Duration::from_secs(LEASE as u64 / 2)))
    }

    pub async fn remove(&self) {
        self.token.cancel();
        let mapping = self.mapping.lock().unwrap().take();
        match mapping {
            Some(Mapping::Pmp(gw)) => pmp_unmap(gw, self.port).await,
            Some(Mapping::Upnp(igd)) => upnp_unmap(&self.http, &igd, self.port).await,
            None => {}
        }
    }
}

fn blocked(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
}

fn default_gateway() -> Option<Ipv4Addr> {
    let text = std::fs::read_to_string("/proc/net/route").ok()?;
    text.lines().skip(1).find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        let gw = u32::from_str_radix(f.get(2)?, 16).ok()?;
        (f.get(1) == Some(&"00000000") && gw != 0).then(|| Ipv4Addr::from(gw.to_le_bytes()))
    })
}

async fn pmp_request(gw: SocketAddr, req: &[u8]) -> Result<Vec<u8>> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    sock.connect(gw).await?;
    let mut wait = Duration::from_millis(250);
    let mut buf = [0u8; 16];
    for _ in 0..4 {
        sock.send(req).await?;
        if let Ok(Ok(n)) = tokio::time::timeout(wait, sock.recv(&mut buf)).await {
            return pmp_reply(&buf[..n], req[1]);
        }

        wait *= 2;
    }

    bail!("No NAT-PMP answer from the router")
}

fn pmp_reply(buf: &[u8], op: u8) -> Result<Vec<u8>> {
    if buf.len() < 12 || buf[0] != 0 || buf[1] != op + 128 {
        bail!("Bad NAT-PMP answer");
    }

    let code = u16::from_be_bytes([buf[2], buf[3]]);
    if code != 0 {
        bail!("The router refused NAT-PMP (code {code})");
    }

    Ok(buf.to_vec())
}

async fn pmp_external(gw: SocketAddr) -> Result<Ipv4Addr> {
    let r = pmp_request(gw, &[0, 0]).await?;

    Ok(Ipv4Addr::new(r[8], r[9], r[10], r[11]))
}

async fn pmp_map(gw: SocketAddr, proto: u8, port: u16, lifetime: u32) -> Result<(u16, u32)> {
    let ext = match lifetime {
        0 => 0,
        _ => port,
    };
    let mut req = vec![0, proto, 0, 0];
    req.extend(port.to_be_bytes());
    req.extend(ext.to_be_bytes());
    req.extend(lifetime.to_be_bytes());
    let r = pmp_request(gw, &req).await?;
    if r.len() < 16 {
        bail!("Short NAT-PMP answer");
    }

    Ok((u16::from_be_bytes([r[10], r[11]]), u32::from_be_bytes([r[12], r[13], r[14], r[15]])))
}

async fn pmp_unmap(gw: SocketAddr, port: u16) {
    for proto in [TCP, UDP] {
        let _ = pmp_map(gw, proto, port, 0).await;
    }
}

fn header(resp: &str, name: &str) -> Option<String> {
    resp.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}

fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{name}>"))? + start;

    Some(xml[start..end].trim())
}

async fn ssdp_search(target: SocketAddr) -> Result<String> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    for st in ["urn:schemas-upnp-org:device:InternetGatewayDevice:1", "urn:schemas-upnp-org:service:WANIPConnection:1"] {
        let msg = format!("M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {st}\r\n\r\n");
        sock.send_to(msg.as_bytes(), target).await?;
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut buf = [0u8; 2048];
    loop {
        let n = match tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
            Ok(r) => r?.0,
            Err(_) => bail!("No router answered UPnP or NAT-PMP"),
        };
        if let Some(loc) = header(&String::from_utf8_lossy(&buf[..n]), "location") {
            return Ok(loc);
        }
    }
}

async fn describe(http: &reqwest::Client, location: &str) -> Result<Igd> {
    let xml = http.get(location).timeout(Duration::from_secs(5)).send().await?.text().await?;
    let base = Url::parse(tag(&xml, "URLBase").unwrap_or(location))?;
    let found = xml
        .split("<service>")
        .skip(1)
        .filter_map(|b| Some((tag(b, "serviceType")?, tag(b, "controlURL")?)))
        .find(|(st, _)| st.contains("WANIPConnection") || st.contains("WANPPPConnection"));
    let (service, control) = found.ok_or_else(|| anyhow!("The router has no port mapping service"))?;
    let control = base.join(control)?;

    Ok(Igd { local: local_ip(&control)?, control, service: service.to_string() })
}

fn local_ip(url: &Url) -> Result<Ipv4Addr> {
    let host: Ipv4Addr = url.host_str().ok_or_else(|| anyhow!("router URL has no host"))?.parse()?;
    let sock = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    sock.connect((host, url.port_or_known_default().unwrap_or(80)))?;

    match sock.local_addr()?.ip() {
        IpAddr::V4(ip) => Ok(ip),
        IpAddr::V6(_) => bail!("router is not on IPv4"),
    }
}

async fn soap(http: &reqwest::Client, igd: &Igd, action: &str, args: &[(&str, String)]) -> Result<String> {
    let body: String = args.iter().map(|(k, v)| format!("<{k}>{v}</{k}>")).collect();
    let env = format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{}\">{body}</u:{action}></s:Body></s:Envelope>\r\n",
        igd.service
    );
    let resp = http
        .post(igd.control.clone())
        .timeout(Duration::from_secs(5))
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", format!("\"{}#{action}\"", igd.service))
        .body(env)
        .send()
        .await?;
    let ok = resp.status().is_success();
    let text = resp.text().await?;
    if ok {
        return Ok(text);
    }

    match tag(&text, "errorCode").and_then(|c| c.parse().ok()) {
        Some(code) => Err(Fault(code).into()),
        None => bail!("The router answered the port mapping with an error"),
    }
}

async fn add_mapping(http: &reqwest::Client, igd: &Igd, proto: &str, port: u16) -> Result<()> {
    for lease in [LEASE, 0] {
        let args = [
            ("NewRemoteHost", String::new()),
            ("NewExternalPort", port.to_string()),
            ("NewProtocol", proto.to_string()),
            ("NewInternalPort", port.to_string()),
            ("NewInternalClient", igd.local.to_string()),
            ("NewEnabled", "1".to_string()),
            ("NewPortMappingDescription", "Peerless".to_string()),
            ("NewLeaseDuration", lease.to_string()),
        ];
        match soap(http, igd, "AddPortMapping", &args).await {
            Err(e) if e.downcast_ref::<Fault>().is_some_and(|f| f.0 == 725) => continue,
            other => return other.map(|_| ()),
        }
    }

    bail!("The router only takes permanent port mappings")
}

async fn upnp_unmap(http: &reqwest::Client, igd: &Igd, port: u16) {
    for proto in ["TCP", "UDP"] {
        let args = [("NewRemoteHost", String::new()), ("NewExternalPort", port.to_string()), ("NewProtocol", proto.to_string())];
        let _ = soap(http, igd, "DeletePortMapping", &args).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    type Log = Arc<Mutex<Vec<String>>>;

    async fn pmp_router(log: Log) -> SocketAddr {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            loop {
                let (n, from) = sock.recv_from(&mut buf).await.unwrap();
                let reply = pmp_answer(&buf[..n]);
                log.lock().unwrap().push(format!("op={} life={}", buf[1], u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]])));
                sock.send_to(&reply, from).await.unwrap();
            }
        });

        addr
    }

    fn pmp_answer(req: &[u8]) -> Vec<u8> {
        let mut out = vec![0, req[1] + 128, 0, 0, 0, 0, 0, 9];
        if req[1] == 0 {
            out.extend([203, 0, 113, 7]);
            return out;
        }

        out.extend(&req[4..12]);

        out
    }

    fn desc(port: u16) -> String {
        format!(
            "<root><URLBase>http://127.0.0.1:{port}/</URLBase><device><serviceList>\
             <service><serviceType>urn:schemas-upnp-org:service:Layer3Forwarding:1</serviceType><controlURL>/l3f</controlURL></service>\
             <service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType><controlURL>/ctl/IPConn</controlURL></service>\
             </serviceList></device></root>"
        )
    }

    fn upnp_answer(req: &str, port: u16) -> (&'static str, String) {
        if req.starts_with("GET /desc.xml") {
            return ("200 OK", desc(port));
        }

        if req.contains("#AddPortMapping") && req.contains("<NewLeaseDuration>3600<") {
            return ("500 Internal Server Error", "<s:Envelope><detail><UPnPError><errorCode>725</errorCode></UPnPError></detail></s:Envelope>".into());
        }

        if req.contains("#GetExternalIPAddress") {
            return ("200 OK", "<NewExternalIPAddress>198.51.100.4</NewExternalIPAddress>".into());
        }

        ("200 OK", String::new())
    }

    fn complete(buf: &[u8]) -> bool {
        let text = String::from_utf8_lossy(buf);
        let end = match text.find("\r\n\r\n") {
            Some(e) => e + 4,
            None => return false,
        };
        let len = header(&text, "content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);

        buf.len() >= end + len
    }

    async fn serve(mut s: TcpStream, port: u16, log: Log) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while !complete(&buf) {
            let n = s.read(&mut chunk).await.unwrap();
            buf.extend_from_slice(&chunk[..n]);
        }

        let req = String::from_utf8_lossy(&buf).to_string();
        let (status, body) = upnp_answer(&req, port);
        log.lock().unwrap().push(req);
        let resp = format!("HTTP/1.1 {status}\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        s.write_all(resp.as_bytes()).await.unwrap();
    }

    async fn upnp_router(log: Log) -> SocketAddr {
        let web = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = web.local_addr().unwrap().port();
        let http_log = log.clone();
        tokio::spawn(async move {
            loop {
                let (s, _) = web.accept().await.unwrap();
                tokio::spawn(serve(s, port, http_log.clone()));
            }
        });

        let ssdp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = ssdp.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            loop {
                let (_, from) = ssdp.recv_from(&mut buf).await.unwrap();
                let reply = format!("HTTP/1.1 200 OK\r\nST: upnp:rootdevice\r\nLOCATION: http://127.0.0.1:{port}/desc.xml\r\n\r\n");
                ssdp.send_to(reply.as_bytes(), from).await.unwrap();
            }
        });

        addr
    }

    async fn nobody() -> SocketAddr {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            loop {
                let _ = sock.recv_from(&mut buf).await;
            }
        });

        addr
    }

    #[tokio::test]
    async fn maps_with_nat_pmp() {
        let log = Log::default();
        let gw = pmp_router(log.clone()).await;
        let pm = PortMap::with_targets(51413, reqwest::Client::new(), Some(gw), nobody().await);
        let (state, renew) = pm.attempt().await.unwrap();
        assert_eq!(state, Forward::Open { method: "NAT-PMP", external: Some("203.0.113.7".parse().unwrap()) });
        assert_eq!(renew, Duration::from_secs(LEASE as u64));
        pm.remove().await;
        assert_eq!(*log.lock().unwrap(), ["op=0 life=0", "op=2 life=7200", "op=1 life=7200", "op=2 life=0", "op=1 life=0"]);
    }

    #[tokio::test]
    async fn maps_with_upnp_after_lease_fallback() {
        let log = Log::default();
        let ssdp = upnp_router(log.clone()).await;
        let pm = PortMap::with_targets(51413, reqwest::Client::new(), None, ssdp);
        let (state, _) = pm.attempt().await.unwrap();
        assert_eq!(state, Forward::Open { method: "UPnP", external: Some("198.51.100.4".parse().unwrap()) });
        pm.remove().await;

        let log = log.lock().unwrap();
        let count = |what: &str| log.iter().filter(|r| r.contains(what)).count();
        assert!(log[0].starts_with("GET /desc.xml"));
        assert!(log[1].starts_with("POST /ctl/IPConn"));
        assert_eq!(count("<NewLeaseDuration>0</NewLeaseDuration>"), 2);
        assert_eq!(count("<NewProtocol>TCP</NewProtocol>"), 3);
        assert_eq!(count("<NewInternalClient>127.0.0.1</NewInternalClient>"), 4);
        assert_eq!(count("#DeletePortMapping"), 2);
    }

    #[tokio::test]
    async fn says_when_no_router_answers() {
        let pm = PortMap::with_targets(51413, reqwest::Client::new(), Some(nobody().await), nobody().await);
        let err = pm.attempt().await.unwrap_err();
        assert_eq!(err.to_string(), "No router answered UPnP or NAT-PMP");
    }

    #[test]
    fn reads_tags_and_headers() {
        assert_eq!(tag("<a><b> x </b></a>", "b"), Some("x"));
        assert_eq!(header("HTTP/1.1 200 OK\r\nLocation: http://r/d.xml\r\n", "LOCATION").as_deref(), Some("http://r/d.xml"));
    }
}
