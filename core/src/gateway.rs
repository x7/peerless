use std::net::Ipv4Addr;

#[cfg(target_os = "linux")]
pub fn find() -> Option<Ipv4Addr> {
    let text = std::fs::read_to_string("/proc/net/route").ok()?;
    text.lines().skip(1).find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        let gw = u32::from_str_radix(f.get(2)?, 16).ok()?;
        (f.get(1) == Some(&"00000000") && gw != 0).then(|| Ipv4Addr::from(gw.to_le_bytes()))
    })
}

#[cfg(windows)]
pub fn find() -> Option<Ipv4Addr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute, MIB_IPFORWARDROW};

    let mut row: MIB_IPFORWARDROW = unsafe { std::mem::zeroed() };
    let code = unsafe { GetBestRoute(0, 0, &mut row) };

    (code == 0 && row.dwForwardNextHop != 0).then(|| Ipv4Addr::from(row.dwForwardNextHop.to_le_bytes()))
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn find() -> Option<Ipv4Addr> {
    let out = std::process::Command::new("/sbin/route").args(["-n", "get", "default"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);

    text.lines().find_map(|l| l.trim().strip_prefix("gateway:")).and_then(|ip| ip.trim().parse().ok())
}
