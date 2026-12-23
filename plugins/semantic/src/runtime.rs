//! Local `llama-server` process manager and EmbeddingGemma 2 HTTP client.
//!
//! Binds strictly to `127.0.0.1:<ephemeral_port>` with no external access.
//! Automatically falls back from Vulkan GPU to CPU if GPU initialization fails.

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::config::{Config, Device};
use crate::models::{self, VECTOR_DIM};

pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub struct EmbedRuntime {
    child: Option<Child>,
    port: u16,
    api_key: String,
    with_media: bool,
    last_used: Instant,
    agent: ureq::Agent,
}

impl EmbedRuntime {
    pub fn new() -> Self {
        models::ensure_tls_provider();
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(Duration::from_secs(120)))
            .build()
            .new_agent();
        Self {
            child: None,
            port: 0,
            api_key: String::new(),
            with_media: false,
            last_used: Instant::now(),
            agent,
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.port = 0;
        self.api_key.clear();
        self.with_media = false;
    }

    pub fn stop_if_idle(&mut self) {
        if self.child.is_some() && self.last_used.elapsed() > IDLE_TIMEOUT {
            self.stop();
        }
    }

    /// Ensures `llama-server` is running; starts with GPU first (if `Device::Auto`),
    /// then retries on CPU if the Vulkan server fails to become healthy.
    pub fn ensure_started(&mut self, cfg: &Config, want_media: bool) -> Result<(), String> {
        let need_media = want_media && cfg.include_media && models::media_model_path(cfg).is_file();
        if let Some(child) = self.child.as_mut() {
            if matches!(child.try_wait(), Ok(None)) && (!need_media || self.with_media) {
                self.last_used = Instant::now();
                return Ok(());
            }
            self.stop();
        }

        let text_model = models::text_model_path(cfg);
        if !text_model.is_file() {
            return Err(cfg
                .t(
                    "Model not downloaded yet. Run \"Download model and engine\" in plugin settings.",
                    "Модель ещё не скачана. Запустите «Скачать модель и движок» в настройках плагина.",
                )
                .into());
        }

        let server_exe = models::llama_server_path(cfg, cfg.device)
            .or_else(|| models::llama_server_path(cfg, Device::Cpu))
            .ok_or_else(|| {
                cfg.t(
                    "llama-server not found. Run \"Download model and engine\" in plugin settings.",
                    "Движок llama-server не найден. Запустите «Скачать модель и движок» в настройках плагина.",
                )
                .to_string()
            })?;

        let gpu_layers = match cfg.device {
            Device::Auto => 999,
            Device::Cpu => 0,
        };

        if let Err(first_err) = self.spawn_server(&server_exe, cfg, need_media, gpu_layers) {
            if gpu_layers > 0 {
                // Automatic fallback to CPU mode when Vulkan driver is unavailable.
                self.stop();
                self.spawn_server(&server_exe, cfg, need_media, 0)
                    .map_err(|cpu_err| format!("GPU failed ({first_err}); CPU fallback failed ({cpu_err})"))?;
            } else {
                return Err(first_err);
            }
        }
        self.last_used = Instant::now();
        Ok(())
    }

    fn spawn_server(
        &mut self,
        exe: &std::path::Path,
        cfg: &Config,
        with_media: bool,
        gpu_layers: u32,
    ) -> Result<(), String> {
        let mut last_err = String::new();
        for _ in 0..3 {
            let port = pick_free_port()?;
            let api_key = random_api_key();
            match self.spawn_on_port(exe, cfg, with_media, gpu_layers, port, &api_key) {
                Ok(child) => {
                    self.child = Some(child);
                    self.port = port;
                    self.api_key = api_key;
                    self.with_media = with_media;
                    return Ok(());
                }
                Err(e) => {
                    let retry = e.contains("exited early");
                    last_err = e;
                    // A port taken between choosing and binding makes the
                    // server exit at once; try another one.
                    if !retry {
                        break;
                    }
                }
            }
        }
        Err(last_err)
    }

    fn spawn_on_port(
        &self,
        exe: &std::path::Path,
        cfg: &Config,
        with_media: bool,
        gpu_layers: u32,
        port: u16,
        api_key: &str,
    ) -> Result<Child, String> {
        let mut cmd = Command::new(exe);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
            #[cfg(unix)]
            {
                let mut ld = dir.as_os_str().to_os_string();
                if let Some(prev) = std::env::var_os("LD_LIBRARY_PATH") {
                    ld.push(":");
                    ld.push(prev);
                }
                cmd.env("LD_LIBRARY_PATH", ld);
            }
        }
        cmd.args([
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--api-key",
            api_key,
            "--embeddings",
            "--pooling",
            "mean",
            "--ctx-size",
            "2048",
            "--batch-size",
            "2048",
            "--ubatch-size",
            "2048",
            "--n-gpu-layers",
            &gpu_layers.to_string(),
            "-m",
        ])
        .arg(models::text_model_path(cfg));

        if with_media {
            cmd.arg("--mmproj").arg(models::media_model_path(cfg));
        }
        if let Some(threads) = cfg.threads {
            cmd.args(["--threads", &threads.to_string()]);
        }

        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
            cmd.creation_flags(0x0800_0000 | 0x0000_4000);
        }

        let mut child = cmd.spawn().map_err(|e| format!("failed to start llama-server: {e}"))?;

        let deadline = Instant::now() + Duration::from_secs(45);
        let health_url = format!("http://127.0.0.1:{port}/health");
        let auth = format!("Bearer {api_key}");
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!("llama-server exited early ({status})"));
            }
            if let Ok(resp) = self.agent.get(&health_url).header("Authorization", &auth).call()
                && resp.status().as_u16() == 200
            {
                return Ok(child);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        let _ = child.kill();
        let _ = child.wait();
        Err("llama-server health check timed out".into())
    }

    /// Embeds a user search query using EmbeddingGemma 2's query prompt.
    pub fn embed_query(&mut self, cfg: &Config, query: &str) -> Result<Vec<f32>, String> {
        self.ensure_started(cfg, false)?;
        let prompt = format!("task: search result | query: {}", query.trim());
        self.request_embedding(&prompt, None)
    }

    /// Embeds a document/code chunk using EmbeddingGemma 2's document prompt.
    pub fn embed_document(&mut self, cfg: &Config, title: &str, text: &str) -> Result<Vec<f32>, String> {
        self.ensure_started(cfg, false)?;
        let prompt = format!("title: {title} | text: {text}");
        self.request_embedding(&prompt, None)
    }

    /// Embeds a JPEG-encoded image using `mmproj`. Falls back to `Err` if media
    /// projector is not loaded or unsupported by the server.
    pub fn embed_image(&mut self, cfg: &Config, jpeg_bytes: &[u8]) -> Result<Vec<f32>, String> {
        self.ensure_started(cfg, true)?;
        if !self.with_media {
            return Err("mmproj not loaded".into());
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg_bytes);
        self.request_embedding("<__media__>", Some(&b64))
    }

    fn request_embedding(&mut self, content: &str, image_b64: Option<&str>) -> Result<Vec<f32>, String> {
        self.last_used = Instant::now();
        let url = format!("http://127.0.0.1:{}/embedding", self.port);
        let body = match image_b64 {
            Some(b64) => serde_json::json!({
                "content": content,
                "image_data": [{ "data": b64, "id": 1 }]
            }),
            None => serde_json::json!({ "content": content }),
        };
        let resp = self
            .agent
            .post(&url)
            .header("Authorization", &format!("Bearer {}", self.api_key))
            .send_json(&body)
            .map_err(|e| format!("embedding request failed: {e}"))?;
        let val: Value = resp
            .into_body()
            .read_json()
            .map_err(|e| format!("invalid embedding JSON: {e}"))?;
        parse_embedding_vector(&val)
    }
}

impl Drop for EmbedRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

fn pick_free_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    listener.local_addr().map(|a| a.port()).map_err(|e| e.to_string())
}

/// Random per-launch API key so other local programs cannot drive the server.
fn random_api_key() -> String {
    let mut bytes = [0u8; 32];
    let mut got = false;
    #[cfg(unix)]
    {
        use std::io::Read as _;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            got = f.read_exact(&mut bytes).is_ok();
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn SystemFunction036(out: *mut u8, len: u32) -> u8;
        }
        got = unsafe { SystemFunction036(bytes.as_mut_ptr(), bytes.len() as u32) } != 0;
    }
    if !got {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let mut h = Sha256::new();
        h.update(std::process::id().to_le_bytes());
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        h.update(now.to_le_bytes());
        h.update(SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        bytes.copy_from_slice(&h.finalize()[..32]);
    }
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Parses llama.cpp `/embedding` response (handles both `[{"embedding": [[...]]}]`,
/// `{"embedding": [...]}` and OpenAI `{"data": [{"embedding": [...]}]}`) and L2-normalizes.
pub fn parse_embedding_vector(val: &Value) -> Result<Vec<f32>, String> {
    let raw = extract_f32_array(val).ok_or_else(|| "missing embedding array in response".to_string())?;
    if raw.is_empty() {
        return Err("empty embedding vector".into());
    }
    let mut vec = raw;
    if vec.len() > VECTOR_DIM {
        vec.truncate(VECTOR_DIM);
    }
    l2_normalize(&mut vec);
    Ok(vec)
}

fn extract_f32_array(val: &Value) -> Option<Vec<f32>> {
    if let Some(arr) = val.as_array() {
        if arr.first().is_some_and(Value::is_number) {
            return Some(arr.iter().filter_map(|v| v.as_f64().map(|f| f as f32)).collect());
        }
        for item in arr {
            if let Some(v) = extract_f32_array(item) {
                return Some(v);
            }
        }
    }
    if let Some(obj) = val.as_object() {
        if let Some(v) = obj.get("embedding").and_then(extract_f32_array) {
            return Some(v);
        }
        if let Some(v) = obj.get("data").and_then(extract_f32_array) {
            return Some(v);
        }
    }
    None
}

pub fn l2_normalize(v: &mut [f32]) {
    let norm: f32 = v.iter().map(|&x| x * x).sum::<f32>().sqrt();
    if norm > 1e-12 {
        let inv = 1.0 / norm;
        for x in v.iter_mut() {
            *x *= inv;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_llama_server_embedding_shapes() {
        let v1 = serde_json::json!([{"index": 0, "embedding": [[3.0, 4.0]]}]);
        let r1 = parse_embedding_vector(&v1).unwrap();
        assert!((r1[0] - 0.6).abs() < 1e-5 && (r1[1] - 0.8).abs() < 1e-5);

        let v2 = serde_json::json!({"embedding": [0.0, 5.0]});
        let r2 = parse_embedding_vector(&v2).unwrap();
        assert!((r2[0]).abs() < 1e-5 && (r2[1] - 1.0).abs() < 1e-5);
    }
}
