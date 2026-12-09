/**
 * 扩展侧共享常量与配置。
 *
 * 协议纪律：`Msg` 的取值必须与 `crates/hypernet-protocol/src/lib.rs`
 * 的 `native_messages` 模块逐字一致。Rust 侧是协议唯一真源（SSOT），
 * 此处仅为浏览器端镜像；修改时先改 Rust，再同步此处。
 */

export const NATIVE_HOST = "com.hypernet.bridge";

export const Msg = {
  // 扩展 → Bridge
  ProbeSize: "probeSize",
  TakeOver: "takeOver",
  QueryStatus: "queryStatus",
  Cancel: "cancel",
  // Bridge → 扩展
  Size: "size",
  Accepted: "accepted",
  Rejected: "rejected",
  Progress: "progress",
  Completed: "completed",
  Failed: "failed",
} as const;

/**
 * 产品接管阈值默认值：100 MiB。
 *
 * 注意：这是 HyPerNet 的产品决策，不是浏览器 Parallel downloading 的
 * 启用阈值。Chromium 的并行下载下限由浏览器版本与 Finch 实验决定，
 * 本扩展不硬编码、不推断其开关状态、不做"是否生效"的二元断言。
 */
export const DEFAULT_THRESHOLD_BYTES = 100 * 1024 * 1024;

export interface Settings {
  enabled: boolean;
  thresholdBytes: number;
}

export async function loadSettings(): Promise<Settings> {
  const values = await chrome.storage.local.get(["enabled", "thresholdBytes"]);
  const rawEnabled = values["enabled"];
  const rawThreshold = values["thresholdBytes"];
  return {
    enabled: typeof rawEnabled === "boolean" ? rawEnabled : true,
    thresholdBytes:
      typeof rawThreshold === "number" && Number.isFinite(rawThreshold) && rawThreshold > 0
        ? rawThreshold
        : DEFAULT_THRESHOLD_BYTES,
  };
}

/**
 * 接管判定：阈值一律来自配置，决策函数内不写死任何字节数。
 * `totalBytes <= 0` 表示来源未知，不构成接管依据。
 */
export function shouldTakeOver(totalBytes: number, thresholdBytes: number): boolean {
  return totalBytes > 0 && totalBytes >= thresholdBytes;
}
