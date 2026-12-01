//! 本地端侧 AI 引擎直连客户端（Named Pipe `\\.\pipe\rime-ai-v1`）。
//!
//! 设计红线：
//! 1. **绝对零阻塞**：`notify_commit` 走有界 `sync_channel` + 独立后台线程，主线程耗时 < 5µs；
//! 2. **硬超时与断路器**：Daemon 未启动时 `CreateFileW` 在 0.02ms 内返回失败，随后退避 1.5s，
//!    保证脱机状态下零卡顿退化回原生清风输入法；单次推理超时仅丢弃本次请求，不锁死后续调用；
//! 3. **五笔单字确定性保护**：调用方严格跳过精确匹配的五笔单字，AI 只介入空码容错、
//!    跨五笔上下文的拼音重排、`zv...vv` 语义反查与智能联想续写。

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct AiRescueItem {
    pub(crate) text: String,
    pub(crate) code: String,
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct AiLookupItem {
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) wubi: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct AiRerankItem {
    idx: usize,
}

#[derive(Debug, Deserialize)]
struct RescueResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    items: Vec<AiRescueItem>,
}

#[derive(Debug, Deserialize)]
struct RerankResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    items: Vec<AiRerankItem>,
}

#[derive(Debug, Deserialize)]
struct LookupResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    items: Vec<AiLookupItem>,
}

/// 外部大模型 Daemon 总开关：默认关闭（纯内置纠错已零显存、零后台运行）；
/// 仅当显式设置环境变量 `WIND_AI_ENABLE=1` 时启用外部 Named Pipe。
pub(crate) fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("WIND_AI_ENABLE").as_deref() == Ok("1"))
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::mpsc::{self, SyncSender};
    use std::sync::{Mutex, OnceLock};
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_NONE, OPEN_EXISTING, ReadFile, WriteFile,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
    use windows::core::PCWSTR;

    const PIPE_NAME: &str = r"\\.\pipe\rime-ai-v1";
    const BACKOFF_MS: u64 = 1500;

    struct PipeClient {
        handle: HANDLE,
        event: HANDLE,
        last_fail: Option<Instant>,
        read_buf: Vec<u8>,
    }

    // SAFETY: HANDLE 仅在 Mutex 保护下于单一线程访问。
    unsafe impl Send for PipeClient {}

    impl PipeClient {
        fn new() -> Self {
            let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                .unwrap_or(INVALID_HANDLE_VALUE);
            Self {
                handle: INVALID_HANDLE_VALUE,
                event,
                last_fail: None,
                read_buf: Vec::with_capacity(4096),
            }
        }

        fn close(&mut self) {
            if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
                self.handle = INVALID_HANDLE_VALUE;
            }
            self.read_buf.clear();
        }

        fn ensure_connected(&mut self) -> bool {
            if self.handle != INVALID_HANDLE_VALUE && !self.handle.is_invalid() {
                return true;
            }
            if let Some(t) = self.last_fail
                && t.elapsed() < Duration::from_millis(BACKOFF_MS)
            {
                return false;
            }
            let wide: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
            let res = unsafe {
                CreateFileW(
                    PCWSTR::from_raw(wide.as_ptr()),
                    (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    None,
                )
            };
            match res {
                Ok(h) if !h.is_invalid() => {
                    self.handle = h;
                    self.last_fail = None;
                    true
                }
                _ => {
                    self.last_fail = Some(Instant::now());
                    false
                }
            }
        }

        fn write_all_timeout(&mut self, data: &[u8], deadline: Instant) -> bool {
            let mut written_total = 0usize;
            while written_total < data.len() {
                let rem = deadline.saturating_duration_since(Instant::now());
                let wait_ms = rem.as_millis().min(u32::MAX as u128) as u32;
                if wait_ms == 0 {
                    return false;
                }
                unsafe {
                    let _ = ResetEvent(self.event);
                    let mut ov = OVERLAPPED {
                        hEvent: self.event,
                        ..Default::default()
                    };
                    let mut n: u32 = 0;
                    let slice = &data[written_total..];
                    let res = WriteFile(self.handle, Some(slice), Some(&mut n), Some(&mut ov));
                    if res.is_err() {
                        if GetLastError() != ERROR_IO_PENDING {
                            return false;
                        }
                        if WaitForSingleObject(self.event, wait_ms) != WAIT_OBJECT_0 {
                            let _ = CancelIoEx(self.handle, Some(&ov));
                            let mut dummy: u32 = 0;
                            let _ = GetOverlappedResult(self.handle, &ov, &mut dummy, true);
                            return false;
                        }
                        if GetOverlappedResult(self.handle, &ov, &mut n, false).is_err() {
                            return false;
                        }
                    }
                    if n == 0 {
                        return false;
                    }
                    written_total += n as usize;
                }
            }
            true
        }

        fn read_line_timeout(&mut self, deadline: Instant) -> Option<Vec<u8>> {
            if let Some(pos) = self.read_buf.iter().position(|&b| b == b'\n') {
                let line = self.read_buf[..pos].to_vec();
                self.read_buf.drain(..=pos);
                return Some(line);
            }
            let mut chunk = [0u8; 2048];
            loop {
                let rem = deadline.saturating_duration_since(Instant::now());
                let wait_ms = rem.as_millis().min(u32::MAX as u128) as u32;
                if wait_ms == 0 {
                    return None;
                }
                unsafe {
                    let _ = ResetEvent(self.event);
                    let mut ov = OVERLAPPED {
                        hEvent: self.event,
                        ..Default::default()
                    };
                    let mut n: u32 = 0;
                    let res = ReadFile(
                        self.handle,
                        Some(&mut chunk),
                        Some(&mut n),
                        Some(&mut ov),
                    );
                    if res.is_err() {
                        if GetLastError() != ERROR_IO_PENDING {
                            return None;
                        }
                        if WaitForSingleObject(self.event, wait_ms) != WAIT_OBJECT_0 {
                            let _ = CancelIoEx(self.handle, Some(&ov));
                            let mut dummy: u32 = 0;
                            let _ = GetOverlappedResult(self.handle, &ov, &mut dummy, true);
                            return None;
                        }
                        if GetOverlappedResult(self.handle, &ov, &mut n, false).is_err() {
                            return None;
                        }
                    }
                    if n == 0 {
                        return None;
                    }
                    self.read_buf.extend_from_slice(&chunk[..n as usize]);
                    if let Some(pos) = self.read_buf.iter().position(|&b| b == b'\n') {
                        let line = self.read_buf[..pos].to_vec();
                        self.read_buf.drain(..=pos);
                        return Some(line);
                    }
                    if self.read_buf.len() > 256 * 1024 {
                        return None;
                    }
                }
            }
        }

        fn request(&mut self, payload: &[u8], timeout_ms: u64) -> Option<String> {
            let mut msg = Vec::with_capacity(payload.len() + 1);
            msg.extend_from_slice(payload);
            if !msg.ends_with(b"\n") {
                msg.push(b'\n');
            }
            let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));

            for attempt in 0..2 {
                if !self.ensure_connected() {
                    return None;
                }
                if self.write_all_timeout(&msg, deadline)
                    && let Some(resp) = self.read_line_timeout(deadline)
                {
                    return String::from_utf8(resp).ok();
                }
                self.close();
                if attempt == 0 && Instant::now() + Duration::from_millis(5) < deadline {
                    continue;
                }
                return None;
            }
            None
        }
    }

    impl Drop for PipeClient {
        fn drop(&mut self) {
            self.close();
            if self.event != INVALID_HANDLE_VALUE && !self.event.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.event);
                }
            }
            let _ = ptr::null::<c_void>();
        }
    }

    static REQ_CLIENT: OnceLock<Mutex<PipeClient>> = OnceLock::new();
    static NOTIFY_TX: OnceLock<SyncSender<Vec<u8>>> = OnceLock::new();

    pub(super) fn request_json(payload: &str, timeout_ms: u64) -> Option<String> {
        let client = REQ_CLIENT.get_or_init(|| Mutex::new(PipeClient::new()));
        let mut guard = client.lock().ok()?;
        guard.request(payload.as_bytes(), timeout_ms)
    }

    pub(super) fn notify_json(payload: Vec<u8>) {
        let tx = NOTIFY_TX.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);
            let _ = thread::Builder::new()
                .name("wind-ai-notify".into())
                .spawn(move || {
                    let mut client = PipeClient::new();
                    while let Ok(msg) = rx.recv() {
                        let _ = client.request(&msg, 80);
                    }
                });
            tx
        });
        let _ = tx.try_send(payload);
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn request_json(_payload: &str, _timeout_ms: u64) -> Option<String> {
        None
    }
    pub(super) fn notify_json(_payload: Vec<u8>) {}
}

/// 异步推送上屏文本到本地 AI Daemon，供 KV-Cache 实时预热（主线程零阻塞）。
pub(crate) fn notify_commit(text: &str) {
    if !enabled() || text.is_empty() {
        return;
    }
    let payload = serde_json::json!({
        "op": "commit",
        "text": text,
    })
    .to_string();
    imp::notify_json(payload.into_bytes());
}

/// 五笔空码单字容错救场。
pub(crate) fn rescue_wubi(code: &str, limit: usize, timeout_ms: u64) -> Vec<AiRescueItem> {
    if !enabled() || code.is_empty() {
        return Vec::new();
    }
    let req = serde_json::json!({
        "op": "rescue",
        "code": code,
        "limit": limit,
    })
    .to_string();
    let Some(resp) = imp::request_json(&req, timeout_ms) else {
        return Vec::new();
    };
    match serde_json::from_str::<RescueResp>(&resp) {
        Ok(r) if r.ok => r.items,
        _ => Vec::new(),
    }
}

/// 跨五笔上下文的拼音候选重排，返回新顺序对应的原下标列表。
pub(crate) fn rerank_pinyin(cands: &[String], timeout_ms: u64) -> Option<Vec<usize>> {
    if !enabled() || cands.len() < 2 {
        return None;
    }
    let req = serde_json::json!({
        "op": "rerank",
        "cands": cands,
    })
    .to_string();
    let resp = imp::request_json(&req, timeout_ms)?;
    let parsed: RerankResp = serde_json::from_str(&resp).ok()?;
    if !parsed.ok || parsed.items.is_empty() {
        return None;
    }
    Some(parsed.items.into_iter().map(|it| it.idx).collect())
}

/// `zv<描述>vv` 触发的语义/偏旁反查。
pub(crate) fn semantic_lookup(query: &str, timeout_ms: u64) -> Vec<AiLookupItem> {
    if !enabled() || query.trim().is_empty() {
        return Vec::new();
    }
    let req = serde_json::json!({
        "op": "lookup",
        "query": query.trim(),
    })
    .to_string();
    let Some(resp) = imp::request_json(&req, timeout_ms) else {
        return Vec::new();
    };
    match serde_json::from_str::<LookupResp>(&resp) {
        Ok(r) if r.ok => r.items,
        _ => Vec::new(),
    }
}

/// 智能联想通道的 AI 上下文续写（将刚上屏的 `just_committed` 追加到 Daemon 的 200 字长上下文后预测）。
pub(crate) fn predict_next(
    just_committed: &str,
    limit: usize,
    timeout_ms: u64,
) -> Vec<AiLookupItem> {
    if !enabled() || just_committed.is_empty() {
        return Vec::new();
    }
    let req = serde_json::json!({
        "op": "predict",
        "limit": limit,
        "append": just_committed,
    })
    .to_string();
    let Some(resp) = imp::request_json(&req, timeout_ms) else {
        return Vec::new();
    };
    match serde_json::from_str::<LookupResp>(&resp) {
        Ok(r) if r.ok => r.items,
        _ => Vec::new(),
    }
}
