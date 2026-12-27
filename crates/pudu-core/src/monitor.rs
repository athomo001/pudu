//! Métricas, procesos y puertos de un host Linux o Windows por la sesión SSH, sin agente.

use base64::Engine;

use crate::ssh::{Remote, SshError};

/// Un solo viaje por muestra.
pub const COMMAND: &str = "export LC_ALL=C; head -n1 /proc/stat; echo ---; cat /proc/meminfo; echo ---; \
    cat /proc/net/dev; echo ---; df -P -k; echo ---; uname -srm; echo ---; \
    cat /proc/net/tcp /proc/net/tcp6 2>/dev/null; echo ---; \
    os=; for mark in \
    /etc/pve:proxmox /etc/proxmox-backup:pbs /etc/unraid-version:unraid /etc/openmediavault:openmediavault \
    /usr/bin/midclt:truenas /etc/synoinfo.conf:synology /etc/config/qpkg.conf:qnap /opt/qradar:qradar \
    /usr/lib/systemd/system/wazuh-manager.service:wazuh /etc/systemd/system/wazuh-manager.service:wazuh /etc/zabbix/zabbix_server.conf:zabbix /opt/splunk/bin/splunk:splunk \
    /etc/graylog/server:graylog /etc/gitlab:gitlab /etc/rancher/k3s:k3s /etc/rancher/rke2:rancher \
    /etc/kubernetes/kubelet.conf:kubernetes /etc/elasticsearch:elasticsearch /etc/grafana/grafana.ini:grafana; \
    do [ -e \"${mark%:*}\" ] && { os=${mark#*:}; break; }; done; \
    [ -n \"$os\" ] || os=$(. /etc/os-release 2>/dev/null; echo \"${ID:-linux}\"); echo \"$os\"";

#[derive(Debug, Default, Clone)]
pub struct Disk {
    pub mount: String,
    pub used: u64,
    pub total: u64,
}

/// Contadores acumulados; CPU y red salen de la diferencia entre dos muestras.
#[derive(Debug, Default, Clone)]
pub struct Sample {
    pub cpu_busy: u64,
    pub cpu_total: u64,
    pub mem_used: u64,
    pub mem_total: u64,
    pub received: u64,
    pub sent: u64,
    pub disks: Vec<Disk>,
    pub system: String,
    /// Puertos TCP que escuchan y se pueden reenviar, sin repetir y en orden.
    pub ports: Vec<u16>,
    /// Plataforma instalada, `ID` de la distribución o `windows`; vacío si no se sabe.
    pub os: String,
}

/// `None` si la salida no es la de un Linux: se informa "no disponible", nunca ceros.
pub fn parse(text: &str) -> Option<Sample> {
    let mut parts = text.split("---\n");
    let cpu: Vec<u64> = parts
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace()
        .take(8)
        .map(|v| v.parse().ok())
        .collect::<Option<_>>()?;
    let idle = cpu.get(3)? + cpu.get(4)?;
    let cpu_total: u64 = cpu.iter().sum();

    let memory = parts.next()?;
    let kib = |name: &str| -> Option<u64> {
        let line = memory.lines().find_map(|l| l.strip_prefix(name))?;
        line.split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
            .map(|v| v * 1024)
    };
    let mem_total = kib("MemTotal:")?;
    let mem_used = mem_total.saturating_sub(kib("MemAvailable:")?);

    let (mut received, mut sent) = (0, 0);
    for line in parts.next()?.lines() {
        let Some((name, values)) = line.split_once(':') else {
            continue;
        };
        if name.trim() == "lo" {
            continue;
        }
        let values: Vec<&str> = values.split_whitespace().collect();
        received += values.first()?.parse::<u64>().ok()?;
        sent += values.get(8)?.parse::<u64>().ok()?;
    }

    let disks = parts
        .next()?
        .lines()
        .filter(|l| l.starts_with("/dev/"))
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            Some(Disk {
                mount: f.get(5..)?.join(" "),
                total: f.get(1)?.parse::<u64>().ok()? * 1024,
                used: f.get(2)?.parse::<u64>().ok()? * 1024,
            })
        })
        .collect();

    Some(Sample {
        cpu_busy: cpu_total.saturating_sub(idle),
        cpu_total,
        mem_used,
        mem_total,
        received,
        sent,
        disks,
        system: parts.next()?.trim().to_string(),
        ports: listening(parts.next().unwrap_or_default()),
        os: parts.next().unwrap_or_default().trim().to_string(),
    })
}

/// Sin SSH, RPC/SMB de Windows ni puertos efímeros.
fn forwardable(mut ports: Vec<u16>) -> Vec<u16> {
    ports.retain(|p| ![0, 22, 135, 139, 445].contains(p) && *p < 49152);
    ports.sort_unstable();
    ports.dedup();
    ports.truncate(60);
    ports
}

/// `/proc/net/tcp{,6}`: solo lo que escucha en todas las interfaces o en loopback.
fn listening(text: &str) -> Vec<u16> {
    const LOCAL: [&str; 5] = [
        "00000000",
        "0100007F",
        "00000000000000000000000000000000",
        "00000000000000000000000001000000",
        "0000000000000000FFFF00000100007F",
    ];
    let ports = text.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let (address, port) = fields.nth(1)?.split_once(':')?;
        // 0A = LISTEN.
        (fields.nth(1)? == "0A" && LOCAL.contains(&address))
            .then(|| u16::from_str_radix(port, 16).ok())?
    });
    forwardable(ports.collect())
}

/// Orden de PowerShell que sirve igual si el shell por defecto es `cmd` o PowerShell.
pub fn powershell(script: &str) -> String {
    let script = format!("$ProgressPreference='SilentlyContinue';{script}");
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!(
        "powershell -NoProfile -NonInteractive -EncodedCommand {}",
        base64::engine::general_purpose::STANDARD.encode(utf16)
    )
}

/// En un Linux la orden falla y se toma como tal.
pub async fn is_windows(remote: &Remote) -> bool {
    remote
        .exec(&powershell("$env:OS"))
        .await
        .is_ok_and(|out| out.contains("Windows_NT"))
}

const WINDOWS_SAMPLE: &str = r#"
$c = Get-CimInstance Win32_PerfRawData_PerfOS_Processor -Filter "Name='_Total'"
"C`t$($c.Timestamp_Sys100NS)`t$($c.PercentProcessorTime)"
$o = Get-CimInstance Win32_OperatingSystem
"M`t$($o.TotalVisibleMemorySize)`t$($o.FreePhysicalMemory)"
Get-CimInstance Win32_PerfRawData_Tcpip_NetworkInterface | % { "N`t$($_.BytesReceivedPersec)`t$($_.BytesSentPersec)" }
Get-CimInstance Win32_LogicalDisk -Filter "DriveType=3" | % { "D`t$($_.DeviceID)`t$($_.Size)`t$($_.FreeSpace)" }
"S`t$($o.Caption)"
Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | ? { $_.LocalAddress -in '0.0.0.0','::','127.0.0.1','::1' } | % { "P`t$($_.LocalPort)" }
"#;

fn parse_windows(text: &str) -> Option<Sample> {
    let mut sample = Sample::default();
    let mut ports = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.trim_end().split('\t').collect();
        let number = |i: usize| fields.get(i)?.parse::<u64>().ok();
        match fields[0] {
            // El contador crudo de "% de procesador" es tiempo ocioso acumulado.
            "C" => {
                sample.cpu_total = number(1)?;
                sample.cpu_busy = sample.cpu_total.saturating_sub(number(2)?);
            }
            "M" => {
                sample.mem_total = number(1)? * 1024;
                sample.mem_used = sample.mem_total.saturating_sub(number(2)? * 1024);
            }
            "N" => {
                sample.received += number(1)?;
                sample.sent += number(2)?;
            }
            "D" => sample.disks.push(Disk {
                mount: fields.get(1)?.to_string(),
                total: number(2)?,
                used: number(2)?.saturating_sub(number(3)?),
            }),
            "S" => sample.system = fields.get(1)?.to_string(),
            "P" => ports.extend(number(1).and_then(|p| u16::try_from(p).ok())),
            _ => {}
        }
    }
    sample.ports = forwardable(ports);
    sample.os = "windows".into();
    (sample.mem_total > 0).then_some(sample)
}

pub async fn sample(remote: &Remote, windows: bool) -> Result<Sample, SshError> {
    let parsed = if windows {
        parse_windows(&remote.exec(&powershell(WINDOWS_SAMPLE)).await?)
    } else {
        parse(&remote.exec(COMMAND).await?)
    };
    parsed.ok_or_else(|| SshError::Command("No disponible en este sistema".into()))
}

/// Sistemas sin `/proc`, donde no hay métricas pero sí se puede saber cuál es.
const OTHER: &str = "sh -c 'uname -s; cat /etc/platform; command -v opnsense-version' 2>/dev/null";

fn other_of(text: &str) -> Option<&'static str> {
    let kernel = text.lines().next()?.trim();
    Some(match kernel {
        "Darwin" => "macos",
        "OpenBSD" => "openbsd",
        "VMkernel" => "esxi",
        "FreeBSD" if text.contains("pfSense") => "pfsense",
        "FreeBSD" if text.contains("opnsense-version") => "opnsense",
        "FreeBSD" => "freebsd",
        _ => return None,
    })
}

pub async fn other_system(remote: &Remote) -> Option<&'static str> {
    other_of(&remote.exec(OTHER).await.ok()?)
}

/// Equipos de red que se delatan solos al conectar.
pub fn device_by_banner(banner: &str) -> Option<&'static str> {
    let banner = banner.to_ascii_lowercase();
    [
        ("rosssh", "mikrotik"),
        ("cisco", "cisco"),
        ("forti", "fortinet"),
        ("paloalto", "paloalto"),
        ("huawei", "huawei"),
        ("comware", "comware"),
    ]
    .iter()
    .find(|(mark, _)| banner.contains(mark))
    .map(|(_, id)| *id)
}

/// Órdenes de solo lectura, cada una en el idioma de un fabricante.
const QUERIES: [&str; 4] = [
    "get system status",
    "show system info",
    "show version",
    "/system resource print",
];

fn device_by_output(text: &str) -> Option<&'static str> {
    let has = |mark: &str| text.contains(mark);
    Some(if has("FortiGate") || has("FortiOS") {
        "fortinet"
    } else if has("sw-version:") && has("model:") {
        "paloalto"
    } else if has("Cisco IOS") || has("Cisco Adaptive") || has("Cisco Nexus") {
        "cisco"
    } else if has("JUNOS") || has("Junos:") {
        "junos"
    } else if has("Arista") {
        "arista"
    } else if has("platform: MikroTik") {
        "mikrotik"
    } else {
        return None;
    })
}

pub async fn network_device(remote: &Remote) -> Option<&'static str> {
    for query in QUERIES {
        if let Ok(out) = remote.exec(query).await
            && let Some(found) = device_by_output(&out)
        {
            return Some(found);
        }
    }
    // PAN-OS no siempre responde a `exec`.
    device_by_output(&remote.ask_shell("show system info").await.ok()?)
}

#[derive(Debug, PartialEq, Clone)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    /// Segundos de CPU acumulados; el porcentaje sale de dos lecturas.
    pub cpu: f64,
    pub memory: u64,
}

const LINUX_PROCESSES: &str =
    "getconf PAGESIZE; getconf CLK_TCK; cat /proc/[0-9]*/stat 2>/dev/null; true";
const WINDOWS_PROCESSES: &str = r#"Get-Process | % { "$($_.Id)`t$([int64]($_.CPU*1000))`t$($_.WorkingSet64)`t$($_.ProcessName)" }"#;

fn parse_stat(text: &str) -> Vec<Process> {
    let mut lines = text.lines();
    let mut number = || lines.next().and_then(|l| l.trim().parse::<u64>().ok());
    let (Some(page), Some(ticks @ 1..)) = (number(), number()) else {
        return Vec::new();
    };
    lines
        .filter_map(|line| {
            // El nombre va entre paréntesis y puede llevar espacios o paréntesis.
            let (pid, rest) = line.split_once(" (")?;
            let (name, rest) = rest.rsplit_once(") ")?;
            let fields: Vec<&str> = rest.split_whitespace().collect();
            let number = |i: usize| fields.get(i)?.parse::<u64>().ok();
            Some(Process {
                pid: pid.parse().ok()?,
                name: name.into(),
                cpu: (number(11)? + number(12)?) as f64 / ticks as f64,
                memory: number(21)? * page,
            })
        })
        // Los hilos del kernel no ocupan memoria ni se pueden terminar.
        .filter(|p| p.memory > 0)
        .collect()
}

pub async fn processes(remote: &Remote, windows: bool) -> Result<Vec<Process>, SshError> {
    if !windows {
        return Ok(parse_stat(&remote.exec(LINUX_PROCESSES).await?));
    }
    let text = remote.exec(&powershell(WINDOWS_PROCESSES)).await?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut fields = line.trim_end().split('\t');
            Some(Process {
                pid: fields.next()?.parse().ok()?,
                cpu: fields.next()?.parse::<f64>().ok()? / 1000.,
                memory: fields.next()?.parse().ok()?,
                name: fields.next()?.into(),
            })
        })
        .collect())
}

/// `force` no deja que el proceso cierre ordenadamente.
pub fn kill_command(pid: u32, force: bool, windows: bool) -> String {
    match (windows, force) {
        (true, _) => powershell(&format!("Stop-Process -Id {pid} -Force -ErrorAction Stop")),
        (false, true) => format!("kill -KILL {pid}"),
        (false, false) => format!("kill -TERM {pid}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_and_rejects_others() {
        let text = "cpu  100 0 50 800 50 0 0 0 0 0\n---\nMemTotal: 1000 kB\nMemAvailable: 400 kB\n---\n\
            Inter-|   Receive\n lo: 9 0 0 0 0 0 0 0 9 0\n eth0: 500 0 0 0 0 0 0 0 70 0\n---\n\
            Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 200 50 150 25% /\n\
            tmpfs 10 0 10 0% /run\n---\nLinux 6.8 x86_64\n";
        let s = parse(text).unwrap();
        assert_eq!((s.cpu_busy, s.cpu_total), (150, 1000));
        assert_eq!((s.mem_used, s.mem_total), (600 * 1024, 1000 * 1024));
        assert_eq!((s.received, s.sent), (500, 70));
        assert_eq!((s.disks.len(), s.disks[0].mount.as_str()), (1, "/"));
        assert_eq!(s.system, "Linux 6.8 x86_64");
        assert!(parse("'head' no se reconoce como un comando").is_none());
    }

    #[test]
    fn network_devices() {
        assert_eq!(device_by_banner("SSH-2.0-ROSSSH"), Some("mikrotik"));
        assert_eq!(device_by_banner("SSH-2.0-Cisco-1.25"), Some("cisco"));
        assert_eq!(device_by_banner("SSH-2.0-OpenSSH_9.6"), None);
        for (text, id) in [
            ("Version: FortiGate-60F v7.2.5", "fortinet"),
            ("model: PA-440\nsw-version: 11.0.2", "paloalto"),
            ("Cisco IOS Software, Version 15.2", "cisco"),
            ("Junos: 21.4R1", "junos"),
        ] {
            assert_eq!(device_by_output(text), Some(id));
        }
        assert_eq!(device_by_output("bash: show: command not found"), None);
    }

    #[test]
    fn systems_without_proc() {
        assert_eq!(other_of("Darwin\n"), Some("macos"));
        assert_eq!(other_of("FreeBSD\npfSense\n"), Some("pfsense"));
        assert_eq!(
            other_of("FreeBSD\n/usr/local/sbin/opnsense-version\n"),
            Some("opnsense")
        );
        assert_eq!(other_of("Linux\n"), None);
    }

    #[test]
    fn listening_ports_stats_and_windows() {
        let tcp = "  sl  local_address rem_address st\n\
            0: 00000000:1F90 00000000:0000 0A x\n 1: 0100007F:1538 00000000:0000 0A x\n\
            2: 3500007F:0035 00000000:0000 0A x\n 3: 00000000:0016 00000000:0000 0A x\n\
            4: 0100007F:2000 0100007F:9999 01 x\n";
        assert_eq!(listening(tcp), [5432, 8080]);
        let stat = "4096\n100\n7 (a) (b)) S 1 1 1 0 -1 0 0 0 0 0 250 50 0 0 20 0 1 0 9 1000 3 0\n";
        let found = parse_stat(stat);
        assert_eq!((found[0].pid, found[0].name.as_str()), (7, "a) (b)"));
        assert_eq!((found[0].cpu, found[0].memory), (3.0, 3 * 4096));
        let windows = "C\t1000\t400\r\nM\t2000\t500\r\nN\t5\t6\r\nD\tC:\t100\t40\r\n\
            S\tWindows Server\r\nP\t3389\r\nP\t445\r\n";
        let s = parse_windows(windows).unwrap();
        assert_eq!(
            (s.cpu_busy, s.cpu_total, s.mem_used),
            (600, 1000, 1500 * 1024)
        );
        assert_eq!((s.disks[0].used, s.ports), (60, vec![3389]));
    }
}
