//! Read-only, on-demand GPU sampling. Never expose command diagnostics to clients.

use std::{process::Stdio, time::Duration};

use axum::{Json, Router, routing::get};
use serde::Serialize;
use serde_json::Value;
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

use crate::{
    api::{ApiResponse, AppState},
    hub_common::clip,
};

const NVIDIA_ARGS: &[&str] = &[
    "--query-gpu=index,name,utilization.gpu,utilization.memory,memory.used,memory.total,temperature.gpu,power.draw",
    "--format=csv,noheader,nounits",
];
const ROCM_ARGS: &[&str] = &[
    "--showproducts",
    "--showuse",
    "--showmemuse",
    "--showmeminfo",
    "vram",
    "--showtemp",
    "--showpower",
    "--json",
];
const OUTPUT_LIMIT: u64 = 128 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize)]
struct GpuDevice {
    index: u32,
    vendor: &'static str,
    name: String,
    utilization_pct: Option<u32>,
    memory_utilization_pct: Option<u32>,
    memory_used_mib: Option<u64>,
    memory_total_mib: Option<u64>,
    temperature_c: Option<u32>,
    power_w: Option<f64>,
}

#[derive(Debug, Serialize)]
struct GpuView {
    available: bool,
    backend: Option<&'static str>,
    driver: Option<String>,
    devices: Vec<GpuDevice>,
    message: String,
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/system/gpu", get(gpu))
}

async fn query(env: &str, bin: &str, args: &[&str]) -> Option<String> {
    let bin = std::env::var_os(env).unwrap_or_else(|| bin.into());
    timeout(TIMEOUT, async {
        let mut child = Command::new(bin)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut output = String::new();
        let size = child
            .stdout
            .take()?
            .take(OUTPUT_LIMIT + 1)
            .read_to_string(&mut output)
            .await
            .ok()?;
        if size as u64 > OUTPUT_LIMIT || !child.wait().await.ok()?.success() {
            return None;
        }
        Some(output)
    })
    .await
    .ok()?
}

async fn gpu() -> Json<ApiResponse<GpuView>> {
    let mut view = GpuView {
        available: false,
        backend: None,
        driver: None,
        devices: Vec::new(),
        message: String::new(),
    };
    for (env, bin, args, parse) in [
        (
            "ZAOOK_NVIDIA_SMI_BIN",
            "nvidia-smi",
            NVIDIA_ARGS,
            parse_nvidia as fn(&str) -> Vec<GpuDevice>,
        ),
        ("ZAOOK_ROCM_SMI_BIN", "rocm-smi", ROCM_ARGS, parse_rocm),
    ] {
        let Some(output) = query(env, bin, args).await else {
            continue;
        };
        view.devices = parse(&output);
        if !view.devices.is_empty() {
            view.available = true;
            view.backend = Some(bin);
            break;
        }
    }
    if !view.available {
        view.message = "未检测到可用的 GPU 或驱动工具".into();
    }
    Json(ApiResponse { data: view })
}

fn power(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

fn parse_nvidia(csv: &str) -> Vec<GpuDevice> {
    csv.lines()
        .filter_map(|line| {
            // Only the product name can contain a quoted comma.
            let (index, rest) = line.split_once(',')?;
            let mut fields = rest.rsplitn(7, ',').map(str::trim);
            let power_w = power(fields.next()?);
            let temperature_c = fields.next()?.parse().ok();
            let memory_total_mib = fields.next()?.parse().ok();
            let memory_used_mib = fields.next()?.parse().ok();
            let memory_utilization_pct = fields.next()?.parse().ok().filter(|v| *v <= 100);
            let utilization_pct = fields.next()?.parse().ok().filter(|v| *v <= 100);
            let name = fields.next()?;
            let name = if let Some(quoted) = name.strip_prefix('"') {
                quoted.strip_suffix('"')?
            } else if name.contains(',') {
                return None;
            } else {
                name
            };
            if name.trim().is_empty() || name == "[N/A]" {
                return None;
            }
            Some(GpuDevice {
                index: index.trim().parse().ok()?,
                vendor: "NVIDIA",
                name: clip(name, 128),
                utilization_pct,
                memory_utilization_pct,
                memory_used_mib,
                memory_total_mib,
                temperature_c,
                power_w,
            })
        })
        .collect()
}

fn parse_rocm(json: &str) -> Vec<GpuDevice> {
    let Ok(Value::Object(cards)) = serde_json::from_str(json) else {
        return Vec::new();
    };
    let mut devices: Vec<_> = cards
        .iter()
        .filter_map(|(id, card)| {
            let index = id.strip_prefix("card")?.parse().ok()?;
            let fields = card.as_object()?;
            let field = |key: &str| {
                let value = fields.get(key)?;
                match value {
                    Value::String(s) => Some(std::borrow::Cow::Borrowed(s.trim())),
                    Value::Number(n) => Some(std::borrow::Cow::Owned(n.to_string())),
                    _ => None,
                }
            };
            let mib = |key| {
                field(key)?
                    .parse::<u64>()
                    .ok()
                    .map(|bytes| bytes / 1_048_576)
            };
            let pct = |key| field(key)?.parse::<u32>().ok().filter(|v| *v <= 100);
            let name = ["Card series", "Card model", "Card SKU"]
                .iter()
                .find_map(|key| {
                    field(key).filter(|s| !matches!(s.as_ref(), "" | "N/A" | "Unknown"))
                });
            let memory_total_mib = mib("VRAM Total Memory (B)");
            let utilization_pct = pct("GPU use (%)");
            if name.is_none() && memory_total_mib.is_none() && utilization_pct.is_none() {
                return None;
            }
            let temperature_c = [
                "Temperature (Sensor edge) (C)",
                "Temperature (Sensor junction) (C)",
                "Temperature (Sensor hotspot) (C)",
            ]
            .iter()
            .find_map(|key| {
                let c = field(key)?.parse::<f64>().ok()?;
                (0.0..=u32::MAX as f64)
                    .contains(&c)
                    .then(|| c.round() as u32)
            });
            let power_w = [
                "Average Graphics Package Power (W)",
                "Current Socket Graphics Package Power (W)",
                "Average Socket Graphics Package Power (W)",
            ]
            .iter()
            .find_map(|key| power(&field(key)?));
            Some(GpuDevice {
                index,
                vendor: "AMD",
                name: clip(name.as_deref().unwrap_or("AMD GPU"), 128),
                utilization_pct,
                memory_utilization_pct: pct("GPU Memory Read/Write Activity (%)"),
                memory_used_mib: mib("VRAM Total Used Memory (B)"),
                memory_total_mib,
                temperature_c,
                power_w,
            })
        })
        .collect();
    devices.sort_unstable_by_key(|d| d.index);
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_multi_card_csv_skips_bad_rows_and_preserves_missing_values() {
        let long = "显".repeat(150);
        let devices = parse_nvidia(&format!(
            " 0 , \"NVIDIA A100, PCIe\" , 81, 23, 512, 40960, 67, 123.50\r\n\
             1, {long}, [N/A], , 0, [N/A], , [N/A]\n\
             bad, GPU, 1, 2, 3, 4, 5, 6\n2, GPU, 15\n3,,1,2,3,4,5,6\n4, extra, GPU, 1,2,3,4,5,6"
        ));
        assert_eq!(devices.len(), 2);
        let first = &devices[0];
        assert_eq!(first.index, 0);
        assert_eq!(first.name, "NVIDIA A100, PCIe");
        assert_eq!(first.utilization_pct, Some(81));
        assert_eq!(first.memory_utilization_pct, Some(23));
        assert_eq!(first.memory_used_mib, Some(512));
        assert_eq!(first.memory_total_mib, Some(40960));
        assert_eq!(first.temperature_c, Some(67));
        assert_eq!(first.power_w, Some(123.5));
        let second = &devices[1];
        assert_eq!(second.index, 1);
        assert_eq!(second.name, format!("{}…", "显".repeat(128)));
        assert_eq!(second.utilization_pct, None);
        assert_eq!(second.memory_utilization_pct, None);
        assert_eq!(second.memory_used_mib, Some(0));
        assert_eq!(second.memory_total_mib, None);
        assert_eq!(second.temperature_c, None);
        assert_eq!(second.power_w, None);
    }

    #[test]
    fn rocm_reads_numeric_and_string_sensors_in_card_order() {
        let devices = parse_rocm(
            r#"{
            "card10":{"Card model":"MI210", "GPU use (%)":"N/A"},
            "system":{"Driver version":"6"}, "card0":{"error":"driver missing"},
            "card2":{"Card series":"AMD Radeon", "GPU use (%)":" 35 ",
                "GPU Memory Read/Write Activity (%)":22,
                "VRAM Total Memory (B)":"8589934592", "VRAM Total Used Memory (B)":1572864,
                "Temperature (Sensor edge) (C)":"N/A", "Temperature (Sensor junction) (C)":"59.6",
                "Current Socket Graphics Package Power (W)":91.25}
        }"#,
        );
        assert_eq!(devices.len(), 2);
        let card = &devices[0];
        assert_eq!(card.index, 2);
        assert_eq!(card.name, "AMD Radeon");
        assert_eq!(card.utilization_pct, Some(35));
        assert_eq!(card.memory_utilization_pct, Some(22));
        assert_eq!(card.memory_total_mib, Some(8192));
        assert_eq!(card.memory_used_mib, Some(1));
        assert_eq!(card.temperature_c, Some(60));
        assert_eq!(card.power_w, Some(91.25));
        assert_eq!(devices[1].name, "MI210");
        assert_eq!(devices[1].utilization_pct, None);
        assert!(parse_rocm("not JSON").is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_gpu_commands() {
        use std::{env, fs, os::unix::fs::PermissionsExt, path::Path};
        // Run the probes in a child so the test suite's environment stays untouched.
        if env::var_os("ZAOOK_GPU_TEST_CHILD").is_none() {
            let dir = env::temp_dir().join(format!("zaook-gpu-{}", crate::auth::random_hex(8)));
            fs::create_dir(&dir).unwrap();
            let status = Command::new(env::current_exe().unwrap())
                .args(["--exact", "gpu::tests::fake_gpu_commands"])
                .env("ZAOOK_GPU_TEST_CHILD", "1")
                .current_dir(&dir)
                .env("ZAOOK_NVIDIA_SMI_BIN", "./fake nvidia")
                .env("ZAOOK_ROCM_SMI_BIN", "./fake rocm")
                .status()
                .await
                .unwrap();
            fs::remove_dir_all(dir).unwrap();
            assert!(status.success());
            return;
        }
        let nvidia = "fake nvidia";
        let rocm = "fake rocm";
        let script = |path: &Path, body: &str| {
            fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        };
        let missing = gpu().await.0.data;
        assert!(!missing.available);
        assert!(!missing.message.is_empty());
        assert!(missing.devices.is_empty());
        script(
            Path::new(nvidia),
            r#"
            [ "$#" = 2 ]
            [ "$1" = '--query-gpu=index,name,utilization.gpu,utilization.memory,memory.used,memory.total,temperature.gpu,power.draw' ]
            [ "$2" = '--format=csv,noheader,nounits' ]
            echo '0, RTX, 42, 1, 2, 3, 4, 5'
        "#,
        );
        let result = gpu().await.0.data;
        assert!(result.available);
        assert_eq!(result.backend, Some("nvidia-smi"));
        assert_eq!(result.devices[0].utilization_pct, Some(42));
        script(
            Path::new(nvidia),
            "echo '0, RTX, 42, 1, 2, 3, 4, 5'; head -c 131072 /dev/zero",
        );
        assert!(!gpu().await.0.data.available);
        script(
            Path::new(nvidia),
            "echo '0, RTX, 42, 1, 2, 3, 4, 5'; exec sleep 20",
        );
        let timed_out = timeout(Duration::from_secs(9), gpu()).await.unwrap();
        assert!(!timed_out.0.data.available);
        script(
            Path::new(nvidia),
            "echo '0, RTX, 42, 1, 2, 3, 4, 5'; echo 'token=private' >&2; exit 1",
        );
        let failed = gpu().await.0.data;
        assert!(!failed.available);
        assert!(!serde_json::to_string(&failed).unwrap().contains("private"));
        script(
            Path::new(rocm),
            r#"
            [ "$#" = 8 ]
            [ "$*" = '--showproducts --showuse --showmemuse --showmeminfo vram --showtemp --showpower --json' ]
            echo '{"card1":{"Card series":"Radeon", "GPU use (%)":"64"}}'
        "#,
        );
        let fallback = gpu().await.0.data;
        assert!(fallback.available);
        assert_eq!(fallback.backend, Some("rocm-smi"));
        assert_eq!(fallback.devices[0].vendor, "AMD");
        assert_eq!(fallback.devices[0].utilization_pct, Some(64));
    }
}
