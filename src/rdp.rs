use std::time::Duration;

#[cfg(any(windows, target_os = "linux"))]
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
use tokio::process::Command;
use tokio::time::timeout;

use crate::config::{Protocol, parse_remote_address};

fn validated_host(host: &str, port: u16) -> Result<&str> {
    ensure!(port != 0, "RDP 端口必须大于 0");
    let (parsed, embedded_port) = parse_remote_address(Protocol::Rdp, host)?;
    let bracketed_ipv6 = parsed.contains(':')
        && host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            == Some(parsed);
    ensure!(
        embedded_port.is_none() && (host == parsed || bracketed_ipv6),
        "RDP 主机字段只填写主机名或 IP 地址"
    );
    Ok(parsed)
}

fn endpoint(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub async fn launch(host: &str, port: u16) -> Result<()> {
    let host = validated_host(host, port)?;
    launch_client(&endpoint(host, port)).await
}

#[cfg(windows)]
async fn launch_client(endpoint: &str) -> Result<()> {
    let mut command = Command::new(crate::local::system_directory()?.join("mstsc.exe"));
    let profile = client_profile(".rdp", &windows_profile(endpoint))?;
    command.arg(&profile);
    spawn_client(
        command,
        profile,
        "无法启动 Windows 远程桌面连接（mstsc.exe）",
    )
}

#[cfg(any(test, windows))]
fn windows_profile(endpoint: &str) -> String {
    // mstsc exposes smart sizing through a connection file.
    format!(
        "full address:s:{endpoint}\r\nscreen mode id:i:1\r\ndynamic resolution:i:1\r\nsmart sizing:i:1\r\n"
    )
}

#[cfg(target_os = "macos")]
async fn launch_client(endpoint: &str) -> Result<()> {
    let output = Command::new("/usr/bin/open")
        .arg(mac_url(endpoint))
        .output()
        .await
        .context("无法启动 macOS 的 open 命令")?;
    ensure!(
        output.status.success(),
        "无法打开 RDP 客户端，请安装支持 rdp:// 的 Windows App · {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

#[cfg(any(test, target_os = "macos"))]
fn mac_url(endpoint: &str) -> String {
    let endpoint = endpoint.replace('[', "%5B").replace(']', "%5D");
    format!("rdp://full%20address=s:{endpoint}&screen%20mode%20id=i:1&dynamic%20resolution=i:1")
}

#[cfg(target_os = "linux")]
async fn launch_client(endpoint: &str) -> Result<()> {
    let mut command = Command::new("remmina");
    let profile = client_profile(".remmina", &remmina_profile(endpoint))?;
    command.arg("-c").arg(&profile);
    spawn_client(
        command,
        profile,
        "无法启动 Remmina，请安装 Remmina 和 RDP 插件",
    )
}

#[cfg(any(test, target_os = "linux"))]
fn remmina_profile(endpoint: &str) -> String {
    format!(
        "[remmina]\nname={endpoint}\nprotocol=RDP\nserver={endpoint}\nresolution_mode=2\nscale=2\n"
    )
}

#[cfg(any(test, windows, target_os = "linux"))]
fn client_profile(suffix: &str, contents: &str) -> Result<tempfile::TempPath> {
    use std::io::Write;
    let mut file = tempfile::Builder::new()
        .prefix("CapTerm-")
        .suffix(suffix)
        .tempfile()
        .context("无法创建 RDP 临时连接文件")?;
    file.write_all(contents.as_bytes())
        .context("无法写入 RDP 临时连接文件")?;
    Ok(file.into_temp_path())
}

#[cfg(any(windows, target_os = "linux"))]
fn spawn_client(
    mut command: Command,
    profile: tempfile::TempPath,
    error_context: &str,
) -> Result<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| error_context.to_owned())?;
    tokio::spawn(async move {
        let _ = child.wait().await;
        drop(profile);
    });
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
async fn launch_client(_endpoint: &str) -> Result<()> {
    anyhow::bail!("当前系统无法启动 RDP 客户端")
}

// MS-RDPBCGR 2.2.1.1: TPKT, X.224 Connection Request, and RDP Negotiation Request.
// Advertise TLS, CredSSP, and CredSSP with early authorization.
const CONNECTION_REQUEST: [u8; 19] = [
    0x03, 0x00, 0x00, 0x13, 0x0e, 0xe0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x08, 0x00, 0x0b,
    0x00, 0x00, 0x00,
];

pub async fn probe(host: &str, port: u16, deadline: Duration) -> Result<()> {
    let host = validated_host(host, port)?;
    timeout(deadline, async {
        let mut stream = TcpStream::connect((host, port))
            .await
            .context("无法连接 RDP 服务")?;
        stream
            .write_all(&CONNECTION_REQUEST)
            .await
            .context("无法发送 RDP 协商请求")?;
        read_confirm(&mut stream).await
    })
    .await
    .context("RDP 协商超时")?
}

async fn read_confirm(stream: &mut TcpStream) -> Result<()> {
    // MS-RDPBCGR 2.2.1.2: a 7-byte X.224 Confirm and optional 8-byte negotiation data.
    let mut header = [0; 4];
    stream
        .read_exact(&mut header)
        .await
        .context("无法读取 RDP 协商响应")?;
    let body_length = match header {
        [0x03, 0x00, 0x00, 0x0b] => 7,
        [0x03, 0x00, 0x00, 0x13] => 15,
        _ => anyhow::bail!("RDP 服务返回了无效的 TPKT 响应"),
    };
    let mut body = [0; 15];
    stream
        .read_exact(&mut body[..body_length])
        .await
        .context("RDP 协商响应不完整")?;
    ensure!(
        usize::from(body[0]) == body_length - 1 && body[1] == 0xd0 && body[6] == 0,
        "RDP 服务返回了无效的 X.224 响应"
    );
    match &body[7..body_length] {
        []
        | [
            0x02,
            _,
            0x08,
            0x00,
            0x00 | 0x01 | 0x02 | 0x08,
            0x00,
            0x00,
            0x00,
        ] => Ok(()),
        [0x03, _, 0x08, 0x00, code @ ..] => {
            let code = u32::from_le_bytes(code.try_into()?);
            anyhow::bail!("RDP 服务拒绝协商（代码 0x{code:08x}）")
        }
        _ => anyhow::bail!("RDP 服务返回了无效的协商响应"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn formats_host_and_port_for_clients() -> Result<()> {
        for (host, expected) in [
            ("PC-01.example", "PC-01.example:3390"),
            ("pc.example.", "pc.example.:3390"),
            ("192.0.2.1", "192.0.2.1:3390"),
            ("::1", "[::1]:3390"),
            ("[2001:db8::1]", "[2001:db8::1]:3390"),
        ] {
            assert_eq!(endpoint(validated_host(host, 3390)?, 3390), expected);
        }
        assert_eq!(
            mac_url("pc.example:3389"),
            "rdp://full%20address=s:pc.example:3389&screen%20mode%20id=i:1&dynamic%20resolution=i:1"
        );
        assert_eq!(
            mac_url("[::1]:3389"),
            "rdp://full%20address=s:%5B::1%5D:3389&screen%20mode%20id=i:1&dynamic%20resolution=i:1"
        );
        Ok(())
    }

    #[test]
    fn external_clients_receive_temporary_windowed_profiles() -> Result<()> {
        let endpoint = "[2001:db8::1]:3390";
        for (suffix, contents, expected) in [
            (
                ".rdp",
                windows_profile(endpoint),
                "full address:s:[2001:db8::1]:3390\r\nscreen mode id:i:1\r\ndynamic resolution:i:1\r\nsmart sizing:i:1\r\n",
            ),
            (
                ".remmina",
                remmina_profile(endpoint),
                "[remmina]\nname=[2001:db8::1]:3390\nprotocol=RDP\nserver=[2001:db8::1]:3390\nresolution_mode=2\nscale=2\n",
            ),
        ] {
            let file = client_profile(suffix, &contents)?;
            let path = file.to_path_buf();
            assert!(path.to_string_lossy().ends_with(suffix));
            assert_eq!(std::fs::read_to_string(&path)?, expected);
            drop(file);
            assert!(!path.try_exists()?);
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_hosts_and_ports() {
        for host in [
            "",
            "-pc",
            "pc:3390",
            "[pc]",
            "pc:abc",
            "pc.example /admin",
            "pc|cmd",
            "pc\\share",
            "pc?s=1",
            "pc&username=s:admin",
            "user@pc",
            "pc%20",
            " pc ",
            "pc\n",
            "rdp://pc",
            "[::1]:3390",
        ] {
            assert!(validated_host(host, 3389).is_err(), "{host:?}");
        }
        assert!(validated_host("pc", 0).is_err());
    }

    #[tokio::test]
    async fn probe_stops_after_rdp_negotiation() -> Result<()> {
        let deadline = Duration::from_secs(5);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let server = async {
            let (mut stream, _) = listener.accept().await?;
            let mut request = [0; CONNECTION_REQUEST.len()];
            stream.read_exact(&mut request).await?;
            assert_eq!(request, CONNECTION_REQUEST);
            stream
                .write_all(&[
                    0x03, 0x00, 0x00, 0x13, 0x0e, 0xd0, 0x00, 0x00, 0x12, 0x34, 0x00, 0x02, 0x00,
                    0x08, 0x00, 0x02, 0x00, 0x00, 0x00,
                ])
                .await?;
            assert_eq!(stream.read(&mut [0]).await?, 0);
            Ok::<(), std::io::Error>(())
        };
        tokio::try_join!(probe("127.0.0.1", port, deadline), async {
            timeout(deadline, server).await??;
            Ok(())
        })?;
        Ok(())
    }
}
