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

    const onCreated: { addListener(callback: (item: DownloadItem) => void): void };
    const onChanged: { addListener(callback: (delta: DownloadDelta) => void): void };
    /** Chrome 官方事件名是 onComplete（无 -d），写错会导致 SW 启动时抛 TypeError。 */
    const onComplete: { addListener(callback: (item: DownloadItem) => void): void };
    const onErased: { addListener(callback: (downloadId: number) => void): void };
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
