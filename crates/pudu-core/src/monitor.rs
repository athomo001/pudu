//! Métricas de un host Linux leídas por la sesión SSH existente, sin agente.

/// Un solo viaje por muestra.
pub const COMMAND: &str = "export LC_ALL=C; head -n1 /proc/stat; echo ---; cat /proc/meminfo; echo ---; \
    cat /proc/net/dev; echo ---; df -P -k; echo ---; uname -srm";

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
    })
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
}
