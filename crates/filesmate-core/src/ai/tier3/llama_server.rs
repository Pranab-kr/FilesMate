use super::{AppError, AppPaths, Command, Process, Stdio, VISION, gbnf::Task, prepare};
use crate::extract::containment::{StderrRingBuffer, spawn_stderr_drain};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const IDLE: Duration = Duration::from_secs(300);
fn preferred_device(list: &str) -> Option<(&str, &str)> {
    list.lines()
        .filter_map(|line| {
            let (id, description) = line.trim().split_once(':')?;
            id.strip_prefix("Vulkan")?.parse::<u32>().ok()?;
            let free = description
                .rsplit_once(", ")?
                .1
                .split_whitespace()
                .next()?
                .parse::<u32>()
                .ok()?;
            let dedicated = description.contains("NVIDIA")
                || description.contains("Radeon RX")
                || description.contains("Intel(R) Arc");
            let name = description.rsplit_once(" (")?.0.trim();
            (free >= 2800 && dedicated).then_some((free, id, name))
        })
        .max()
        .map(|(_, id, name)| (id, name))
}

async fn vulkan_device(exe: &Path) -> Option<(String, String)> {
    use tokio::io::AsyncReadExt;
    let mut cmd = Command::new(exe);
    cmd.arg("--list-devices").stderr(Stdio::null());
    let mut probe = Process::spawn_with_output(cmd, 2 << 30, Stdio::piped()).ok()?;
    let mut output = String::new();
    tokio::time::timeout(Duration::from_secs(8), async {
        probe
            .child
            .stdout
            .take()?
            .take(16384)
            .read_to_string(&mut output)
            .await
            .ok()?;
        probe.child.wait().await.ok()?.success().then_some(())
    })
    .await
    .ok()??;
    preferred_device(&output).map(|(id, name)| (id.to_owned(), name.to_owned()))
}
fn failure(message: &str) -> AppError {
    AppError::WorkerCrashed(message.into())
}

#[cfg(windows)]
fn owns_socket(pid: u32, port: u16) -> bool {
    use windows_sys::Win32::{
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
        },
        Networking::WinSock::AF_INET,
    };
    let mut size = 0;
    // SAFETY: first request the byte count, then supply a DWORD-aligned
    // allocation and validate the returned row count before reading it.
    unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        );
        if !(4..=16 * 1024 * 1024).contains(&size) {
            return false;
        }
        let mut buf = vec![0u32; (size as usize).div_ceil(4)];
        if GetExtendedTcpTable(
            buf.as_mut_ptr().cast(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        ) != 0
        {
            return false;
        }
        let count = buf[0] as usize;
        if count > (buf.len() * 4 - 4) / size_of::<MIB_TCPROW_OWNER_PID>() {
            return false;
        }
        let rows =
            std::slice::from_raw_parts(buf.as_ptr().add(1).cast::<MIB_TCPROW_OWNER_PID>(), count);
        rows.iter().any(|row| {
            row.dwOwningPid == pid
                && row.dwLocalAddr.to_ne_bytes() == [127, 0, 0, 1]
                && u16::from_be(row.dwLocalPort as u16) == port
        })
    }
}
#[cfg(target_os = "linux")]
fn owns_socket(pid: u32, port: u16) -> bool {
    let address = format!("0100007F:{port:04X}");
    let Ok(tcp) = std::fs::read_to_string("/proc/net/tcp") else {
        return false;
    };
    let inode = tcp.lines().find_map(|line| {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.get(1) == Some(&address.as_str()) && fields.get(3) == Some(&"0A") {
            fields.get(9).copied()
        } else {
            None
        }
    });
    let Some(inode) = inode else { return false };
    let target = format!("socket:[{inode}]");
    std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| std::fs::read_link(e.path()).is_ok_and(|p| p == Path::new(&target)))
    })
}

fn port_from_log(log: &str) -> Option<u16> {
    log.lines()
        .rev()
        .filter(|line| line.contains("listening") || line.contains("server is running"))
        .find_map(|line| {
            let digits = line
                .split_once("127.0.0.1:")?
                .1
                .split(|c: char| !c.is_ascii_digit())
                .next()?;
            digits.parse::<u16>().ok().filter(|p| *p != 0)
        })
}

struct Server {
    device: String,
    process: Process,
    token: String,
    port: u16,
    pack: &'static str,
    last: Instant,
}
impl Server {
    async fn launch(
        exe: &Path,
        dir: &Path,
        pack: &'static str,
        gpu: bool,
    ) -> Result<Self, AppError> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| failure("Random source unavailable"))?;
        let token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let mut cmd = Command::new(exe);
        cmd.args([
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--offline",
            "--no-webui",
            "--parallel",
            "1",
            "--alias",
            "filesmate",
            "--ctx-size",
            "4096",
            "-ngl",
            if gpu { "auto" } else { "0" },
            "--threads",
        ])
        .arg(
            num_cpus::get_physical()
                .saturating_sub(1)
                .clamp(2, 8)
                .to_string(),
        )
        .arg("--model")
        .arg(dir.join("model.gguf"))
        .env("LLAMA_API_KEY", &token)
        .stderr(Stdio::piped());
        let managed = std::env::var_os(super::LLAMA).is_none();
        let device = if gpu && managed && exe.with_file_name("ggml-vulkan.dll").is_file() {
            vulkan_device(exe).await
        } else {
            None
        };
        let device = if let Some((id, name)) = device {
            cmd.args(["--device", &id]);
            name
        } else if !gpu || managed {
            cmd.args(["--device", "none", "--no-mmproj-offload"]);
            "CPU".into()
        } else {
            "custom engine".into()
        };
        if pack == VISION {
            cmd.arg("--mmproj").arg(dir.join("mmproj.gguf"));
        }
        let mut process = Process::spawn(cmd, 6 << 30)?;
        let log = StderrRingBuffer::new(65536);
        spawn_stderr_drain(process.child.stderr.take().unwrap(), log.clone());
        let start = Instant::now();
        let port = loop {
            if !process.alive()? {
                return Err(failure(
                    "Local inference failed to start. Check the runtime and model.",
                ));
            }
            if let Some(port) = port_from_log(&log.snapshot_lossy()) {
                break port;
            }
            if start.elapsed() > Duration::from_secs(100) {
                return Err(AppError::WorkerTimeout("Local model startup".into()));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let mut server = Self {
            device,
            process,
            token,
            port,
            pack,
            last: Instant::now(),
        };
        let probe = json!({"model":"filesmate","messages":[{"role":"user","content":"Hi"}],"max_tokens":1,"stream":false});
        // The HTTP listener can start before weights have finished loading.
        // Only a 503 is retryable; never proceed past an open endpoint.
        loop {
            match server.request(None).await?.0 {
                401 => match server.request(Some(probe.clone())).await? {
                    (200, response) if response["choices"][0]["message"].is_object() => break,
                    (503, _) => {}
                    _ => return Err(failure("Authenticated inference probe failed.")),
                },
                503 => {}
                _ => return Err(failure("Inference server does not enforce authentication.")),
            }
            if start.elapsed() > Duration::from_secs(100) {
                return Err(AppError::WorkerTimeout("Local model loading".into()));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok(server)
    }

    async fn request(&mut self, body: Option<Value>) -> Result<(u16, Value), AppError> {
        if !self.process.alive()? {
            return Err(failure("Model process stopped."));
        }
        let (pid, port, token) = (self.process.guard.pid(), self.port, self.token.clone());
        tokio::task::spawn_blocking(move || {
            if !owns_socket(pid, port) {
                return Err(failure("Could not confirm local model listener."));
            }
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(180)))
                .http_status_as_error(false)
                .build()
                .into();
            let base = format!("http://127.0.0.1:{port}/v1");
            let mut response = match body {
                None => agent.get(format!("{base}/models")).call(),
                Some(payload) => agent
                    .post(format!("{base}/chat/completions"))
                    .header("Authorization", format!("Bearer {token}"))
                    .header("Content-Type", "application/json")
                    .send(serde_json::to_vec(&payload)?.as_slice()),
            }
            .map_err(|_| failure("Local inference request failed."))?;
            let code = response.status().as_u16();
            if code != 200 {
                return Ok((code, Value::Null));
            }
            let bytes = response
                .body_mut()
                .with_config()
                .limit(1 << 20)
                .read_to_vec()
                .map_err(|_| failure("Invalid inference response."))?;
            Ok((code, serde_json::from_slice(&bytes)?))
        })
        .await
        .map_err(|_| failure("Inference task failed."))?
    }
}

type DeviceListener = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default, Clone)]
pub struct Vision {
    slot: Arc<Mutex<Option<Server>>>,
    on_device: Option<DeviceListener>,
}
impl Vision {
    pub fn with_device_listener(&self, listener: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self {
            slot: self.slot.clone(),
            on_device: Some(Arc::new(listener)),
        }
    }
    pub async fn unload(&self) {
        self.slot.lock().await.take();
    }
    /// Prevent another request from opening this pack between unload and deletion.
    /// Called on the model manager's blocking I/O thread.
    pub fn delete_pack(&self, paths: &AppPaths, id: &str) -> Result<u64, AppError> {
        let mut slot = self.slot.blocking_lock();
        if slot.as_ref().is_some_and(|server| server.pack == id) {
            let mut server = slot.take().unwrap();
            server.process.guard.terminate_tree();
            tokio::runtime::Handle::current().block_on(server.process.child.wait())?;
        }
        crate::ai::packs::delete(paths, id)
    }
    pub async fn complete(
        &self,
        paths: &AppPaths,
        task: Task,
        prompt: String,
        image: Option<String>,
    ) -> Result<Value, AppError> {
        super::pause::run(paths, "vision", self.generate(paths, task, prompt, image)).await
    }
    async fn generate(
        &self,
        paths: &AppPaths,
        task: Task,
        prompt: String,
        image: Option<String>,
    ) -> Result<Value, AppError> {
        let pack = VISION;
        let mut slot = self.slot.lock().await;
        if slot
            .as_ref()
            .is_some_and(|s| s.pack != pack || s.last.elapsed() >= IDLE)
        {
            slot.take();
        }
        if slot.is_none() {
            let paths = paths.clone();
            let (exe, dir) = tokio::task::spawn_blocking(move || prepare(&paths, pack))
                .await
                .map_err(|_| failure("Pack verification failed."))??;
            // llama.cpp probes its compiled GPU backends; retry without
            // offload when the runtime cannot allocate GPU memory.
            *slot = Some(match Server::launch(&exe, &dir, pack, true).await {
                Ok(server) => server,
                Err(AppError::WorkerCrashed(_) | AppError::WorkerTimeout(_)) => {
                    Server::launch(&exe, &dir, pack, false).await?
                }
                Err(e) => return Err(e),
            });
            let weak = Arc::downgrade(&self.slot);
            let pid = slot.as_ref().unwrap().process.guard.pid();
            tokio::spawn(async move {
                let mut wait = IDLE;
                loop {
                    tokio::time::sleep(wait).await;
                    let Some(state) = weak.upgrade() else { break };
                    let mut slot = state.lock().await;
                    let Some(server) = slot.as_ref().filter(|s| s.process.guard.pid() == pid)
                    else {
                        break;
                    };
                    wait = IDLE.saturating_sub(server.last.elapsed());
                    if wait.is_zero() {
                        slot.take();
                        break;
                    }
                }
            });
        }
        let mut server = slot.take().unwrap();
        if let Some(report) = &self.on_device {
            report(&server.device);
        }
        let (code, reply) = server.request(Some(task.request(prompt, image))).await?;
        if code != 200 {
            return Err(failure(
                "The picture model could not read this image. Check its setup in Settings.",
            ));
        }
        server.last = Instant::now();
        *slot = Some(server);
        let text = reply["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or_default();
        // A truncated generation is a missing title, not a crashed worker.
        Ok(serde_json::from_str(text).unwrap_or(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skips_shared_graphics_and_low_vram() {
        let list = "Available devices:\n Vulkan0: Intel(R) UHD Graphics (8060 MiB, 7401 MiB free)\n Vulkan1: NVIDIA GeForce RTX 2050 (3964 MiB, 3369 MiB free)";
        assert_eq!(
            preferred_device(list),
            Some(("Vulkan1", "NVIDIA GeForce RTX 2050"))
        );
        assert_eq!(preferred_device(&list.replace("3369", "1200")), None);
    }
    #[tokio::test]
    async fn startup_waits_for_loading_requires_auth_and_unloads_the_listener() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp
            .path()
            .join(format!("inference-fixture{}", std::env::consts::EXE_SUFFIX));
        assert!(
            std::process::Command::new("rustc")
                .args(["--edition=2024", "tests/common/inference_fixture.rs", "-o"])
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Server::launch(&exe, &tmp.path().join("open-model"), VISION, false)
                .await
                .is_err()
        );
        let server = Server::launch(&exe, tmp.path(), VISION, false)
            .await
            .unwrap();
        let port = server.port;
        let pid = server.process.guard.pid();
        let (tx, rx) = std::sync::mpsc::channel();
        let assistant =
            Vision::default().with_device_listener(move |name| tx.send(name.to_owned()).unwrap());
        assert_eq!(server.device, "CPU");
        *assistant.slot.lock().await = Some(server);
        let result = assistant
            .complete(
                &AppPaths::from_override_root(tmp.path()),
                Task::Title,
                "Describe".into(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(result["title"], "Blue boat");
        assert_eq!(rx.try_recv().unwrap(), "CPU");
        assistant.unload().await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while owns_socket(pid, port) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    #[test]
    fn only_a_real_owned_listener_is_accepted() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let port = port_from_log(&format!("server is listening on http://{addr}")).unwrap();
        assert!(owns_socket(std::process::id(), port));
        assert!(!owns_socket(1, port));
        assert_eq!(
            port_from_log("server is listening on http://0.0.0.0:1234"),
            None
        );
    }
}
