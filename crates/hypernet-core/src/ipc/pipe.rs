//! 命名管道 Win32 封装（手写 FFI，延续 hypernet-nics 的做法，避免 windows-rs 版本漂移）。
//!
//! 设计要点：
//! - 服务端实例用 `PIPE_REJECT_REMOTE_CLIENTS`，远端无法连接。
//! - DACL 通过 SDDL 显式设置：SYSTEM / Administrators 完全控制，交互用户（IU）读写。
//!   注意 `IU` 是 Interactive Users 而非 Authenticated Users；服务模式下由
//!   `service_sddl()` 按安装用户 SID 收紧，缺 `install.sid` 时 fail-closed
//!   （仅 SYSTEM/Administrators，不回退 IU），见 `DEFAULT_SDDL` / `service_sddl_with`。
//! - 阻塞模式（PIPE_WAIT），每连接一线程；连接数上限由实例数控制。
//! - 读侧按行切分，处理粘包与半包。

use std::ffi::c_void;
use std::io;

pub type Handle = isize;
pub const INVALID_HANDLE_VALUE: Handle = -1;

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
const PIPE_WAIT: u32 = 0x0000_0000;
const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
/// 并发管道实例上限（N-17）。原 255 个空闲实例可把 accept 循环饿死：
/// 达到上限后 `CreateNamedPipeW` 持续返回 ERROR_PIPE_BUSY，新客户端无法接入。
/// 32 个实例远高于正常并发（UI 每次 RPC 新建短连接），配合空闲超时足够。
const MAX_PIPE_INSTANCES: u32 = 32;
/// 会话空闲超时（N-17）：同步 ReadFile 无法设超时，用 PeekNamedPipe 轮询，
/// 超过该时长无数据即视为死连接并关闭，释放实例。
const SESSION_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// 握手阶段超时（N-17）：连接后未在 10s 内完成 hello/auth 即关闭。
/// 若只靠 300s 会话超时，32 个空闲连接可占满实例数长达 5 分钟。
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
pub const ERROR_PIPE_BUSY: u32 = 231;
const ERROR_PIPE_CONNECTED: u32 = 535;
const SDDL_REVISION_1: u32 = 1;

#[repr(C)]
struct SecurityAttributes {
    n_length: u32,
    lp_security_descriptor: *mut c_void,
    b_inherit_handle: i32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(
        name: *const u16,
        open_mode: u32,
        pipe_mode: u32,
        max_instances: u32,
        out_buffer_size: u32,
        in_buffer_size: u32,
        default_timeout: u32,
        sa: *const SecurityAttributes,
    ) -> Handle;
    fn ConnectNamedPipe(pipe: Handle, overlapped: *mut c_void) -> i32;
    fn DisconnectNamedPipe(pipe: Handle) -> i32;
    fn ReadFile(h: Handle, buf: *mut u8, n: u32, read: *mut u32, ov: *mut c_void) -> i32;
    fn WriteFile(h: Handle, buf: *const u8, n: u32, written: *mut u32, ov: *mut c_void) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn GetLastError() -> u32;
    fn GetNamedPipeClientProcessId(pipe: Handle, pid: *mut u32) -> i32;
    fn PeekNamedPipe(
        pipe: Handle,
        buf: *mut c_void,
        n: u32,
        read: *mut u32,
        avail: *mut u32,
        left: *mut u32,
    ) -> i32;
    fn LocalFree(p: *mut c_void) -> *mut c_void;
}

#[link(name = "advapi32")]
extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        revision: u32,
        sd: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn ImpersonateNamedPipeClient(pipe: Handle) -> i32;
    fn RevertToSelf() -> i32;
}

fn last_error() -> io::Error {
    io::Error::from_raw_os_error(unsafe { GetLastError() } as i32)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 默认 DACL：SYSTEM 与管理员完全控制，**交互登录用户**可读写。
/// 不授予 Everyone/匿名/网络登录用户；远端连接另由 `PIPE_REJECT_REMOTE_CLIENTS` 拒绝。
pub const DEFAULT_SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)";

/// 构造只授予 SYSTEM/管理员/指定用户读写权限的 DACL 字符串。
pub fn sddl_for_sid(sid: &str) -> String {
    format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;{sid})")
}

/// 服务模式 DACL：SYSTEM/管理员完全控制，**仅安装用户**读写。
///
/// N-02：默认 `IU` 会让同机任意交互用户都能连管道并读取 `download.list`
/// （任务 URL/落盘路径/出口）。安装时把安装者 SID 写入 `install.sid`，
/// 此处据此收紧；文件缺失（开发/未安装）时回退默认，避免破坏本地调试。
pub fn installed_sddl() -> String {
    if let Some(sid) = crate::process::install_user_sid() {
        return sddl_for_sid(&sid);
    }
    DEFAULT_SDDL.to_string()
}

/// 服务模式 DACL（N-02 升级场景）：`install.sid` 缺失时**不再回退 IU**，
/// 只保留 SYSTEM/管理员。旧版本服务升级后若未重新执行 `--install`，
/// 回退到 `IU` 会让同机任意交互用户读取 download.list（含 URL/路径/出口）。
/// 宁可让界面连不上并记录告警，也不能静默放宽权限边界。
pub fn service_sddl_with(sid: Option<&str>) -> String {
    match sid {
        Some(sid) => sddl_for_sid(sid),
        None => "D:(A;;GA;;;SY)(A;;GA;;;BA)".to_string(),
    }
}

pub fn service_sddl() -> String {
    service_sddl_with(crate::process::install_user_sid().as_deref())
}

/// 客户端身份模拟（RAII）：`Drop` 时必定 `RevertToSelf`，
/// 覆盖提前返回与 panic，避免线程带着客户端身份继续执行（N-01）。
pub struct Impersonation {
    active: bool,
}

impl Drop for Impersonation {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                RevertToSelf();
            }
        }
    }
}

/// 一个管道实例（服务端）。
pub struct PipeInstance {
    handle: Handle,
    read_buf: Vec<u8>,
    read_pos: usize,
    read_len: usize,
    /// 会话空闲超时（N-17）：超时无数据即关闭，释放实例。
    idle: std::time::Duration,
}

impl PipeInstance {
    /// 创建一个尚未连接的实例。
    pub fn create(path: &str, sddl: &str) -> io::Result<Self> {
        let name = to_wide(path);
        let sddl_w = to_wide(sddl);

        let mut sd: *mut c_void = std::ptr::null_mut();
        let mut sd_size: u32 = 0;
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                &mut sd_size,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }

        let sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: sd,
            b_inherit_handle: 0,
        };

        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                MAX_PIPE_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &sa,
            )
        };

        // 描述符已复制进内核对象，可以释放
        unsafe {
            LocalFree(sd);
        }

        if handle == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }

        Ok(Self {
            handle,
            read_buf: vec![0u8; hypernet_protocol::MAX_MESSAGE_BYTES + 2],
            read_pos: 0,
            read_len: 0,
            idle: HANDSHAKE_TIMEOUT,
        })
    }

    /// 阻塞等待客户端连接。
    pub fn wait_for_client(&self) -> io::Result<()> {
        let ok = unsafe { ConnectNamedPipe(self.handle, std::ptr::null_mut()) };
        if ok != 0 {
            return Ok(());
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_PIPE_CONNECTED {
            // 客户端在 ConnectNamedPipe 之前就接上了，属正常情况
            return Ok(());
        }
        Err(io::Error::from_raw_os_error(err as i32))
    }

    /// 取已连接客户端的进程 ID。
    pub fn client_pid(&self) -> Option<u32> {
        let mut pid: u32 = 0;
        let ok = unsafe { GetNamedPipeClientProcessId(self.handle, &mut pid) };
        if ok != 0 {
            Some(pid)
        } else {
            None
        }
    }

    /// 模拟已连接客户端的身份（N-01）。返回的 guard 存活期间，
    /// 当前线程以调用者令牌执行；`Drop` 自动 `RevertToSelf`。
    ///
    /// 仅应在管道已完成连接、且服务端持有 `SeImpersonatePrivilege`
    /// （LocalSystem 具备）时调用；失败返回 None，调用方须按失败处理。
    pub fn impersonate(&self) -> Option<Impersonation> {
        let ok = unsafe { ImpersonateNamedPipeClient(self.handle) };
        if ok != 0 {
            Some(Impersonation { active: true })
        } else {
            None
        }
    }

    /// 认证完成后放宽空闲超时（N-17）：握手阶段 10s，正常会话 300s。
    pub fn mark_established(&mut self) {
        self.idle = SESSION_IDLE_TIMEOUT;
    }

    /// 读一行（\n 结尾，自动去掉 \r）。EOF 返回 None。
    ///
    /// 帧内容上限为协议约定的 [`hypernet_protocol::MAX_MESSAGE_BYTES`]（复审 R5）：
    /// 读缓冲额外留 2 字节给 `\r\n`，因此内容恰好等于上限时仍可通过；
    /// 超过上限返回 InvalidData，由会话层回一个结构化错误再断开。
    pub fn read_line(&mut self) -> io::Result<Option<String>> {
        let max_line = hypernet_protocol::MAX_MESSAGE_BYTES;
        loop {
            // 缓冲区里已有换行？
            if let Some(idx) = self.read_buf[self.read_pos..self.read_len]
                .iter()
                .position(|&b| b == b'\n')
            {
                let line_end = self.read_pos + idx;
                // 换行分支同样要校验内容长度（复审 R5）：缓冲留了 CRLF 余量，
                // 若不在这里检查，恰好超上限 1~2 字节的帧会被放行。
                let mut content_end = line_end;
                if content_end > self.read_pos && self.read_buf[content_end - 1] == b'\r' {
                    content_end -= 1;
                }
                if content_end - self.read_pos > max_line {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("单帧超过协议上限 {max_line} 字节"),
                    ));
                }
                let mut line = String::from_utf8_lossy(&self.read_buf[self.read_pos..line_end]).into_owned();
                self.read_pos = line_end + 1;
                if line.ends_with('\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }

            // 内容已超过上限（还没遇到换行）：拒绝。留 1 字节给可能的 `\r`，
            // 缓冲本身另有 1 字节余量。
            if self.read_pos > self.read_len
                || self.read_len - self.read_pos > max_line + 1
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("单帧超过协议上限 {max_line} 字节"),
                ));
            }

            // 剩余数据前移，腾出空间
            if self.read_pos > 0 {
                self.read_buf.copy_within(self.read_pos..self.read_len, 0);
                self.read_len -= self.read_pos;
                self.read_pos = 0;
            }
            if self.read_len == self.read_buf.len() {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "单帧超长"));
            }

            // N-17：空闲超时。同步 ReadFile 没有超时语义，这里先 PeekNamedPipe
            // 轮询到有数据再进入阻塞读；长时间无数据视为死连接，返回 None
            // 让会话层关闭并释放实例，避免空闲连接占满实例数饿死服务。
            {
                let deadline = std::time::Instant::now() + self.idle;
                loop {
                    let mut avail: u32 = 0;
                    let ok = unsafe {
                        PeekNamedPipe(
                            self.handle,
                            std::ptr::null_mut(),
                            0,
                            std::ptr::null_mut(),
                            &mut avail,
                            std::ptr::null_mut(),
                        )
                    };
                    if ok == 0 {
                        let err = unsafe { GetLastError() };
                        if err == 109 || err == 233 {
                            return Ok(None);
                        }
                        return Err(io::Error::from_raw_os_error(err as i32));
                    }
                    if avail > 0 {
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }

            let mut n: u32 = 0;
            let ok = unsafe {
                ReadFile(
                    self.handle,
                    self.read_buf[self.read_len..].as_mut_ptr(),
                    (self.read_buf.len() - self.read_len) as u32,
                    &mut n,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                // ERROR_BROKEN_PIPE(109) / ERROR_PIPE_NOT_CONNECTED(233)
                if err == 109 || err == 233 {
                    if self.read_len > self.read_pos {
                        // N-19：先剥离可选 CR 再按内容长度校验，与换行分支一致。
                        // 否则 65537 字节且末字节非 CR 的帧会被放行。
                        let mut end = self.read_len;
                        if end > self.read_pos && self.read_buf[end - 1] == b'\r' {
                            end -= 1;
                        }
                        let content_len = end - self.read_pos;
                        if content_len > max_line {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("单帧超过协议上限 {max_line} 字节"),
                            ));
                        }
                        let line = String::from_utf8_lossy(&self.read_buf[self.read_pos..end])
                            .into_owned();
                        self.read_pos = self.read_len;
                        return Ok(Some(line));
                    }
                    return Ok(None);
                }
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            if n == 0 {
                return Ok(None);
            }
            self.read_len += n as usize;
        }
    }

    /// 写一行（自动补 \n）并刷新。
    pub fn write_line(&self, line: &str) -> io::Result<()> {
        // N-19：响应侧同样受帧上限约束，避免服务端产生客户端无法解析的超长帧
        //（例如 download.list 任务过多）。超限直接报错，由调用方裁剪或分页。
        let max_line = hypernet_protocol::MAX_MESSAGE_BYTES;
        if line.len() > max_line {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("响应超过协议上限 {max_line} 字节"),
            ));
        }
        let mut data = Vec::with_capacity(line.len() + 1);
        data.extend_from_slice(line.as_bytes());
        data.push(b'\n');

        let mut written_total = 0usize;
        while written_total < data.len() {
            let mut written: u32 = 0;
            let ok = unsafe {
                WriteFile(
                    self.handle,
                    data[written_total..].as_ptr(),
                    (data.len() - written_total) as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(last_error());
            }
            if written == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "写入 0 字节"));
            }
            written_total += written as usize;
        }
        Ok(())
    }

    /// 断开当前客户端，实例可重新 ConnectNamedPipe。
    pub fn disconnect(&self) {
        unsafe {
            DisconnectNamedPipe(self.handle);
        }
    }
}

impl Drop for PipeInstance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sddl_for_sid_grants_only_system_admin_and_user() {
        let sddl = sddl_for_sid("S-1-5-21-1-2-3-1001");
        assert!(sddl.contains("(A;;GA;;;SY)"), "应授予 SYSTEM 完全控制");
        assert!(sddl.contains("(A;;GA;;;BA)"), "应授予管理员完全控制");
        assert!(
            sddl.contains("(A;;GRGW;;;S-1-5-21-1-2-3-1001)"),
            "应授予安装用户读写"
        );
        assert!(!sddl.contains(";;;IU"), "不得再向所有交互用户开放");
    }

    #[test]
    fn default_sddl_keeps_iu_fallback() {
        // 未安装（开发/console）场景回退默认，避免破坏本地调试。
        assert!(DEFAULT_SDDL.contains(";;;IU"));
    }

    #[test]
    fn service_sddl_fails_closed_without_install_sid() {
        let sddl = service_sddl_with(None);
        assert!(sddl.contains("(A;;GA;;;SY)"));
        assert!(sddl.contains("(A;;GA;;;BA)"));
        assert!(!sddl.contains(";;;IU"), "服务升级缺 install.sid 时不得放宽给所有交互用户");
        assert!(!service_sddl_with(Some("S-1-5-21-1-2-3-1001")).contains(";;;IU"));
    }
}
