import type { AppEntry, Device } from "./types";

export function matchesQuery(app: AppEntry, text: string): boolean {
  return !text || app.packageName.toLowerCase().includes(text)
    || app.baseApkPath.toLowerCase().includes(text);
}

export function nextApp(
  pending: Map<string, AppEntry>, selected: string | null, visible: Set<string>, query: string,
): AppEntry | undefined {
  if (selected && pending.has(selected)) return pending.get(selected);
  for (const name of visible) {
    if (pending.has(name)) return pending.get(name);
  }
  if (query) {
    for (const app of pending.values()) {
      if (matchesQuery(app, query)) return app;
    }
  }
  return pending.values().next().value;
}

export function deviceStatus({ status }: Device): string {
  switch (status) {
    case "device": return "已连接";
    case "unauthorized": return "请在手机上允许 USB 调试";
    case "offline": return "设备离线，请重新连接";
    case "no": return "当前账户没有 USB 访问权限";
    default: return `设备不可用（${status}）`;
  }
}

export function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "操作失败，未返回错误详情。";
}

export function formatSize(bytes: number): string {
  if (bytes >= 1073741824) return `${(bytes / 1073741824).toFixed(2)} GiB`;
  if (bytes < 1024) return `${bytes} B`;
  return bytes >= 1048576 ? `${(bytes / 1048576).toFixed(1)} MiB` : `${Math.ceil(bytes / 1024)} KiB`;
}

export function compressionSummary(original: number, output: number): string {
  if (original <= 0 || output <= 0) throw new Error("文件大小必须为正数");
  const ratio = (output / original * 100).toFixed(1);
  const delta = original - output;
  if (delta === 0) return "大小不变";
  return `压缩后为原始的 ${ratio}% · ${delta > 0 ? "节省" : "增加"} ${formatSize(Math.abs(delta))}`;
}
