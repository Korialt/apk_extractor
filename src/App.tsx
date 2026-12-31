import { open } from "@tauri-apps/plugin-dialog";
import { memo, useEffect, useState } from "react";
import { deviceStatus, errorText, formatSize } from "./scan";
import { useScanner } from "./useScanner";
import type { AppEntry, BundleFormat, Theme } from "./types";

function appName(app: AppEntry): string {
  return app.label?.trim() || app.packageName;
}

function FormatSwitch({ value, onChange, disabled }: { value: BundleFormat; onChange: (value: BundleFormat) => void; disabled: boolean }) {
  return (
    <div className="format-switch" aria-label="打包格式">
      <button type="button" className={value === "apks" ? "active" : ""} disabled={disabled} onClick={() => onChange("apks")}>
        APKS
      </button>
      <button type="button" className={value === "xapk" ? "active" : ""} disabled={disabled} onClick={() => onChange("xapk")}>
        XAPK
      </button>
    </div>
  );
}

function AppIcon({ app }: { app: AppEntry }) {
  if (app.iconDataUrl) {
    return <img className="app-icon" src={app.iconDataUrl} alt="" />;
  }
  return <div className="app-icon placeholder" />;
}

const AppRow = memo(function AppRow({
  app,
  active,
  disabled,
  onSelect,
}: {
  app: AppEntry;
  active: boolean;
  disabled: boolean;
  onSelect: (app: AppEntry) => void;
}) {
  return (
    <button type="button" data-package={app.packageName} className={active ? "app-row active" : "app-row"} disabled={disabled} onClick={() => onSelect(app)}>
      <AppIcon app={app} />
      <div className="app-main">
        <strong>{appName(app)}</strong>
        <code title={app.packageName}>{app.packageName}</code>
        <span title={app.baseApkPath}>{app.baseApkPath}</span>
      </div>
    </button>
  );
});

function PathList({ title, paths }: { title: string; paths: string[] }) {
  return (
    <div className="path-block">
      <div className="path-block-title">{title}</div>
      {paths.length === 0 ? (
        <p className="empty-inline">暂无路径</p>
      ) : (
        <div className="path-list compact">
          {paths.map((path) => (
            <code key={path} title={path}>
              {path}
            </code>
          ))}
        </div>
      )}
    </div>
  );
}

export default function App() {
  const [theme, setTheme] = useState<Theme>("light");
  const [outputDir, setOutputDir] = useState("exports");
  const [format, setFormat] = useState<BundleFormat>("apks");
  const scan = useScanner();
  const { selectedApp, stage, apps, filtered, completed, failed, paths, logs } = scan;
  const scanning = stage !== "idle";
  const locked = scan.exporting || scan.previewing || scan.cleaning;
  const single = paths.length === 1;
  const progress = apps.length > 0 ? Math.round(completed / apps.length * 100) : 0;
  const canRetry = !locked && !scanning && !scan.stopped;
  const localFiles = scan.exported
    ? [scan.exported.outputFile, ...scan.exported.pulledFiles.filter(path => path !== scan.exported?.outputFile)]
    : [];

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  async function chooseOutputDir() {
    try {
      const selected = await open({ directory: true, multiple: false, title: "选择输出目录" });
      if (typeof selected === "string") setOutputDir(selected);
    } catch (error) {
      scan.log(errorText(error));
    }
  }

  return (
    <main className="app-shell">
      <aside className="sidebar">
        <div className="brand">
          <div>
            <h1>APK Split Extractor</h1>
            <p>提取 Android 应用与分包</p>
          </div>
          <button type="button" className="theme-toggle" onClick={() => setTheme(theme === "light" ? "dark" : "light")}>
            {theme === "light" ? "深色" : "浅色"}
          </button>
        </div>

        <section className="panel">
          <label className="user-field">
            Android 用户 ID
            <input value={scan.userId} disabled={scanning || locked} inputMode="numeric" maxLength={10}
              placeholder="当前用户" onChange={event => scan.setUserId(event.target.value)} />
          </label>
          {scanning ? (
            <button type="button" className="stop" disabled={stage === "stopping"} onClick={() => void scan.stop()}>
              {stage === "stopping" ? "正在停止…" : "停止扫描"}
            </button>
          ) : (
            <button type="button" className="primary" disabled={locked} onClick={() => void scan.start()}>
              扫描第三方应用
            </button>
          )}
          <p className="status" role="status">{scan.status}</p>
          {scan.deviceInfo && <small className="muted">{scan.deviceInfo}</small>}
          <div className="progress-block">
            <div className="progress-bar" data-indeterminate={scanning && apps.length === 0}>
              <div className="progress-fill" style={{ width: scanning && !apps.length ? "42%" : `${progress}%` }} />
            </div>
            <div className="progress-meta">
              <span>应用信息 {completed} / {apps.length}</span>
              <span>{formatSize(scan.bytes)}</span>
            </div>
            {stage === "reading" && (
              <small className="reading" title={scan.activeNames.join("、")}>
                {scan.exporting ? "导出期间暂停读取" : scan.activeNames.join("、") || "正在读取缓存…"}
              </small>
            )}
          </div>
        </section>

        <section className="panel stats">
          <div><small>已读图标</small><span>{scan.icons}</span></div>
          <div><small>缓存命中</small><span>{scan.hits}</span></div>
          <div>
            <small>缓存大小 {scan.cacheSize === null ? "—" : formatSize(scan.cacheSize)}</small>
            <button type="button" disabled={scanning || locked || !scan.cacheSize} onClick={() => void scan.clearCache()}>清除缓存</button>
          </div>
          {failed.length > 0 && <button type="button" disabled={!canRetry} onClick={() => scan.retry(failed)}>
            重试 {failed.length} 个失败项
          </button>}
        </section>

        <section className="panel">
          <div className="panel-title">导出设置</div>
          {single ? <div className="single-format">单个 APK 文件</div> :
            <FormatSwitch value={format} onChange={setFormat} disabled={scan.exporting} />}
          <label className="field-block">
            输出目录
            <div className="inline-field">
              <input value={outputDir} disabled={scan.exporting} onChange={event => setOutputDir(event.target.value)} />
              <button type="button" disabled={scan.exporting} onClick={() => void chooseOutputDir()}>选择</button>
            </div>
          </label>
          <button type="button" className="primary" disabled={locked || !selectedApp || !paths.length || !outputDir.trim()}
            onClick={() => void scan.exportSelected(outputDir, format)}>
            {scan.exporting ? "正在导出…" : "导出应用"}
          </button>
        </section>
      </aside>

      <section className="content">
        <header className="toolbar">
          <div>
            <h2>应用列表 <small>{filtered.length} / {apps.length}</small></h2>
            <p>{stage === "reading" ? "正在补全应用名和图标，已可选择导出" : "选择应用查看 APK 路径"}</p>
          </div>
          <div className="toolbar-actions">
            <input type="search" value={scan.query} onChange={event => scan.updateQuery(event.target.value)}
              aria-label="搜索应用" placeholder="搜索应用名、包名或 APK 路径" />
          </div>
        </header>
        <div className="workspace">
          <section className="app-list-panel">
            <div className="app-list" ref={scan.list}>
              {!filtered.length && <div className="empty">{
                apps.length ? stage === "reading" ? "暂未匹配，正在补全应用名…" : "没有匹配的应用"
                  : scanning ? scan.status : scan.status === "就绪" ? "点击“扫描第三方应用”开始。" : scan.status
              }</div>}
              {filtered.map(app => (
                <AppRow key={app.packageName} app={app} active={app.packageName === selectedApp?.packageName}
                  disabled={scan.previewing || scan.exporting} onSelect={scan.select} />
              ))}
            </div>
          </section>
          <aside className="detail-panel">
            <section className="detail-section">
              <div className="section-header compact">
                <h3>选择详情</h3>
                {paths.length > 0 && <span>{single ? "APK" : format.toUpperCase()}</span>}
              </div>
              {selectedApp ? (
                <div className="selected-app">
                  <AppIcon app={selectedApp} />
                  <div>
                    <strong>{appName(selectedApp)}</strong>
                    <code title={selectedApp.packageName}>{selectedApp.packageName}</code>
                    {selectedApp.versionCode !== null && <small>版本号 {selectedApp.versionCode}</small>}
                    {selectedApp.state === "failed" && <button type="button" disabled={!canRetry}
                      onClick={() => scan.retry([selectedApp])}>重新读取应用信息</button>}
                  </div>
                </div>
              ) : <p className="empty-inline">尚未选择应用。</p>}
            </section>
            <PathList title="设备 APK 路径" paths={paths} />
            <PathList title="本地导出文件" paths={localFiles} />
            <section className="detail-section">
              <div className="section-header compact"><h3>日志</h3><span>{logs.length} 条</span></div>
              <div className="log-list">
                {logs.length === 0 ? <p className="empty-inline">暂无日志</p> :
                  logs.slice().reverse().map((line, i) => <p key={`${logs.length - i}-${line}`}>{line}</p>)}
              </div>
            </section>
          </aside>
        </div>
      </section>

      {stage === "choosing" && (
        <div className="modal-backdrop">
          <section className="device-modal" role="dialog" aria-modal="true" aria-label="选择设备">
            <h3>选择设备</h3>
            <div className="device-list">
              {scan.devices.map(device => (
                <button type="button" className="device-option" key={device.serial} disabled={device.status !== "device"}
                  onClick={() => scan.chooseDevice(device.serial)}>
                  <span className="device-serial">{device.serial}</span>
                  <small>{deviceStatus(device)}</small>
                </button>
              ))}
            </div>
            <div className="modal-actions"><button type="button" onClick={() => void scan.stop()}>取消</button></div>
          </section>
        </div>
      )}
    </main>
  );
}
