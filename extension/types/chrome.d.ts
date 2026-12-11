/**
 * 扩展编译所需的最小 Chrome API 声明。
 *
 * 有意不引入 @types/chrome：本骨架只依赖少量稳定 API，且本机前端依赖中
 * 未安装该包；新增 API 时在此按实际用到的签名补充即可。
 */
declare namespace chrome {
  namespace downloads {
    interface DownloadItem {
      id: number;
      url: string;
      finalUrl?: string;
      filename: string;
      referrer?: string;
      totalBytes?: number;
      bytesReceived?: number;
      state?: string;
    }

    interface DownloadDelta {
      id: number;
      totalBytes?: { previous?: number; current?: number };
      state?: { previous?: string; current?: string };
    }

    function cancel(downloadId: number): Promise<boolean>;
    /** 按 id 查询下载项；onCreated 阶段 filename 可能尚未确定，用于二次补全。 */
    function search(query: { id: number }): Promise<DownloadItem[]>;
    /** 取消后清理浏览器下载记录，避免"浏览器副本还在"的误判。 */
    function erase(query: { id: number }): Promise<void>;
    /** 接管失败回退：重新发起浏览器原生下载，返回新下载项 id。 */
    function download(options: {
      url: string;
      filename?: string;
      referrer?: string;
      conflictAction?: string;
      saveAs?: boolean;
    }): Promise<number>;

    /** Chromium 专有：返回 true 并暂不调用 suggest 可挂起另存为对话框。 */
    const onDeterminingFilename:
      | {
          addListener(
            callback: (
              item: DownloadItem,
              suggest: (suggestion?: { filename?: string; conflictAction?: string }) => void,
            ) => boolean,
          ): void;
        }
      | undefined;

    const onCreated: { addListener(callback: (item: DownloadItem) => void): void };
    const onChanged: { addListener(callback: (delta: DownloadDelta) => void): void };
    /** Chrome 官方事件名是 onComplete（无 -d），写错会导致 SW 启动时抛 TypeError。 */
    const onComplete: { addListener(callback: (item: DownloadItem) => void): void };
    const onErased: { addListener(callback: (downloadId: number) => void): void };
  }

  namespace cookies {
    interface Cookie {
      name: string;
      value: string;
      domain: string;
      path: string;
      secure: boolean;
      httpOnly: boolean;
      hostOnly: boolean;
    }

    function getAll(details: { url: string; storeId?: string }): Promise<Cookie[]>;
  }

  namespace runtime {
    const id: string;
    const lastError: { message?: string } | undefined;

    interface Port {
      onMessage: { addListener(callback: (message: unknown) => void): void };
      onDisconnect: { addListener(callback: () => void): void };
      postMessage(message: unknown): void;
      disconnect(): void;
    }

    function connectNative(application: string): Port;
    function openOptionsPage(): Promise<void>;
  }

  namespace storage {
    const local: {
      get(keys: string[]): Promise<Record<string, unknown>>;
      set(items: Record<string, unknown>): Promise<void>;
      remove(keys: string[]): Promise<void>;
    };
    const onChanged: { addListener(callback: () => void): void };
  }

  /** M-03：接管受理后的终态监控依赖 alarms 周期唤醒（SW 空闲会被回收）。 */
  namespace alarms {
    interface Alarm {
      name: string;
      scheduledTime: number;
    }
    function create(
      name: string,
      info: { delayInMinutes?: number; periodInMinutes?: number; when?: number },
    ): Promise<void>;
    function clear(name: string): Promise<boolean>;
    const onAlarm: { addListener(callback: (alarm: Alarm) => void): void };
  }

  namespace permissions {
    interface Permissions {
      origins?: string[];
      permissions?: string[];
    }

    function request(permissions: Permissions): Promise<boolean>;
    function contains(permissions: Permissions): Promise<boolean>;
  }

  namespace action {
    const onClicked: { addListener(callback: () => void): void };
  }
}
