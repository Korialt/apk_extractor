import { Channel, invoke } from "@tauri-apps/api/core";
import { confirm } from "@tauri-apps/plugin-dialog";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { compressionSummary, deviceStatus, errorText, formatSize, matchesQuery, nextApp } from "./scan";
import type { AppEntry, CacheBatch, Catalog, Details, Device, ExportOptions, ExportProgress, ExportResult, Preview } from "./types";

interface Scan {
  id: number;
  stopped: boolean;
  started: number;
  pause: Promise<void> | null;
  resume?: () => void;
  selected: string | null;
}

type Stage = "idle" | "detecting" | "choosing" | "listing" | "reading" | "stopping";

export function useScanner() {
  const current = useRef<Scan | null>(null);
  const stopRequested = useRef(false);
  const visible = useRef(new Set<string>());
  const search = useRef("");
  const [query, setQuery] = useState("");
  const [apps, setApps] = useState<AppEntry[]>([]);
  const [stage, setStage] = useState<Stage>("idle");
  const [status, setStatus] = useState("就绪");
  const [devices, setDevices] = useState<Device[]>([]);
  const [deviceInfo, setDeviceInfo] = useState("");
  const [userId, setUserId] = useState("");
  const [selected, setSelected] = useState<string | null>(null);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [packing, setPacking] = useState<ExportProgress | null>(null);
  const paths = preview?.paths ?? [];
  const firstFrame = useRef<Scan | null>(null);
  const [exported, setExported] = useState<ExportResult | null>(null);
  const [exporting, setExporting] = useState(false);
  const [previewing, setPreviewing] = useState(false);
  const [activeNames, setActiveNames] = useState<string[]>([]);
  const [hits, setHits] = useState(0);
  const [bytes, setBytes] = useState(0);
  const [cacheSize, setCacheSize] = useState<number | null>(null);
  const [cleaning, setCleaning] = useState(false);
  const [logs, setLogs] = useState<string[]>([]);
  const list = useRef<HTMLDivElement>(null);
  const filtered = useMemo(() => {
    const text = query.trim().toLowerCase();
    return text ? apps.filter(app => matchesQuery(app, text)) : apps;
  }, [apps, query]);
  const selectedApp = useMemo(() => apps.find(app => app.packageName === selected), [apps, selected]);
  const { failed, completed, icons } = useMemo(() => ({
    failed: apps.filter(app => app.state === "failed"),
    completed: apps.filter(app => app.state !== "pending").length,
    icons: apps.filter(app => app.iconDataUrl).length,
  }), [apps]);
  const log = useCallback((message: string) => {
    const line = `${new Date().toLocaleTimeString()}  ${message}`;
    setLogs(lines => [...lines.slice(-179), line]);
  }, []);

  useEffect(() => {
    const scan = firstFrame.current;
    if (!scan || !apps.length) return;
    firstFrame.current = null;
    requestAnimationFrame(() => {
      if (scan === current.current) log(`列表已可操作，耗时 ${Math.round(performance.now() - scan.started)} 毫秒。`);
    });
  }, [apps, log]);

  function updateQuery(value: string) {
    search.current = value.trim().toLowerCase();
    setQuery(value);
  }

  // 只在可见列表的成员改变时重新观察，图标更新不影响行的位置。
  const rowNames = useMemo(() => filtered.map(app => app.packageName).join(" "), [filtered]);
  useEffect(() => {
    const rows = visible.current;
    rows.clear();
    const observer = new IntersectionObserver(entries => {
      for (const entry of entries) {
        const name = entry.target.getAttribute("data-package");
        if (!name) continue;
        if (entry.isIntersecting) rows.add(name);
        else rows.delete(name);
      }
    });
    list.current?.querySelectorAll("[data-package]").forEach(row => observer.observe(row));
    return () => observer.disconnect();
  }, [rowNames]);

  const refreshCache = useCallback(async (clear: boolean) => {
    try {
      const size = await invoke<number>("cache_size", { clear });
      setCacheSize(size);
      if (clear) log("已清除图标缓存。");
    } catch (error) {
      log(errorText(error));
    }
  }, [log]);

  useEffect(() => { void refreshCache(false); }, [refreshCache]);

  async function clearCache() {
    setCleaning(true);
    try {
      if (await confirm("清除所有设备的应用图标缓存？", { title: "清除缓存", kind: "warning" })) {
        await refreshCache(true);
      }
    } catch (error) {
      log(errorText(error));
    } finally {
      setCleaning(false);
    }
  }

  async function readDetails(scan: Scan, entries: AppEntry[], retry: boolean) {
    setStage("reading");
    const pending = new Map(entries.map(app => [app.packageName, app]));
    const updates = new Map<string, AppEntry>();
    const reading = new Set<string>();
    const valid = () => scan === current.current && !scan.stopped;
    let loaded = 0;
    let errors = 0;
    let timer: number | undefined;

    function flush() {
      window.clearTimeout(timer);
      timer = undefined;
      if (!updates.size || scan !== current.current) return;
      const batch = new Map(updates);
      updates.clear();
      setApps(previous => previous.map(app => batch.get(app.packageName) ?? app));
    }

    function queue(app: AppEntry) {
      updates.set(app.packageName, app);
      if (timer === undefined) timer = window.setTimeout(flush, 45);
    }

    async function worker() {
      while (valid()) {
        if (scan.pause) {
          await scan.pause;
          continue;
        }
        const entry = nextApp(pending, scan.selected, visible.current, search.current);
        if (!entry) break;
        const packageName = entry.packageName;
        pending.delete(packageName);
        reading.add(packageName);
        setActiveNames([...reading]);
        try {
          const info = await invoke<Details | null>("inspect_app", { scanId: scan.id, packageName });
          if (!valid()) return;
          if (!info) {
            pending.set(packageName, entry);
            continue;
          }
          setBytes(total => total + info.transferred);
          if (info.notice) log(`${packageName} · ${info.notice}`);
          if (info.warning) {
            errors++;
            log(`${packageName} · ${info.warning}`);
          }
          queue({ ...entry, background: info.background, iconDataUrl: info.iconDataUrl, state: info.warning ? "failed" : "ready" });
        } catch (error) {
          if (!valid()) return;
          errors++;
          queue({ ...entry, state: "failed" });
          const reason = errorText(error);
          log(`${packageName} · ${reason}`);
          if (/device .*not found|device offline|device unauthorized|no devices\/emulators found|device disconnected/i.test(reason)) {
            setStatus("设备已断开，请重新连接后扫描");
            await stop(scan, false);
          }
        } finally {
          reading.delete(packageName);
          if (current.current === scan) setActiveNames([...reading]);
        }
      }
    }

    try {
      if (!retry) {
        for (let offset = 0; offset < entries.length && valid();) {
          const batch = await invoke<CacheBatch>("cached_apps", { scanId: scan.id, offset });
          if (!valid()) return;
          if (batch.count < 1) throw new Error("应用缓存列表返回了无效的读取数量。");
          offset += batch.count;
          batch.warnings.forEach(log);
          for (const item of batch.hits) {
            const entry = pending.get(item.packageName);
            if (!entry) throw new Error("收到不属于本次扫描的缓存记录。");
            pending.delete(item.packageName);
            queue({ ...entry, ...item, state: "ready" });
          }
          loaded += batch.hits.length;
          setHits(loaded);
        }
        flush();
      }
      await Promise.all([worker(), worker()]);
      const received = await invoke<number>("scan_read_bytes", { scanId: scan.id });
      if (scan === current.current) setBytes(received);
      if (valid()) {
        const duration = ((performance.now() - scan.started) / 1000).toFixed(2);
        log(`${retry ? "重试" : "扫描"}完成，耗时 ${duration} 秒，命中 ${loaded} 项，累计读取 ${formatSize(received)}，失败 ${errors} 项。`);
      }
    } catch (error) {
      if (valid()) {
        log(errorText(error));
        setStatus("图标读取失败，已保留列表");
      }
    } finally {
      flush();
      if (current.current === scan) {
        setStage("idle");
        setActiveNames([]);
        void refreshCache(false);
      }
    }
  }

  async function loadList(scan: Scan, serial: string) {
    setStage("listing");
    setStatus("正在获取应用列表");
    try {
      const result = await invoke<Catalog>("scan_apps", {
        scanId: scan.id, serial, userId: userId.trim() === "" ? null : Number(userId),
      });
      if (scan !== current.current || scan.stopped) return;
      const rows = result.apps.map<AppEntry>(app => ({ ...app, background: null, iconDataUrl: null, state: "pending" }));
      const elapsed = Math.round(performance.now() - scan.started);
      setDeviceInfo(`${serial} · 用户 ${result.userId}`);
      firstFrame.current = rows.length ? scan : null;
      setApps(rows);
      setStatus(rows.length ? `已找到 ${rows.length} 个应用` : "此用户没有第三方应用");
      log(`用户 ${result.userId} · 获取 ${rows.length} 个应用耗时 ${elapsed} 毫秒。`);
      const { userMs, packagesMs, retryMs, parseMs } = result.timing;
      log([
        userMs !== null && `用户查询与连接 ${userMs} ms`,
        `列表查询 ${packagesMs} ms`,
        retryMs !== null && `兼容重试 ${retryMs} ms`,
        `解析排序 ${parseMs} ms`,
      ].filter(Boolean).join(" · "));
      if (!result.hasVersions) log("设备不支持查询版本号，缓存有效期为一天。");
      await readDetails(scan, rows, false);
    } catch (error) {
      if (!scan.stopped) {
        log(errorText(error));
        setStatus("应用列表获取失败");
      }
    } finally {
      if (current.current === scan) setStage("idle");
    }
  }

  async function start() {
    if (userId.trim() && (!/^\d+$/.test(userId.trim()) || Number(userId) > 2147483647)) {
      setStatus("请输入有效的 Android 用户 ID");
      return;
    }
    setStage("detecting");
    setStatus("检测设备");
    setApps([]);
    setSelected(null);
    setPreview(null);
    setExported(null);
    setDeviceInfo("");
    setLogs([]);
    setBytes(0);
    setHits(0);
    setDevices([]);
    firstFrame.current = null;
    current.current = null;
    stopRequested.current = false;
    const started = performance.now();
    try {
      const id = await invoke<number>("begin_scan");
      const scan: Scan = { id, started, stopped: false, pause: null, selected: null };
      current.current = scan;
      if (stopRequested.current) {
        await stop(scan);
        setStage("idle");
        return;
      }
      const found = await invoke<Device[]>("list_devices", { scanId: id });
      if (scan.stopped) { setStage("idle"); return; }
      log(`ADB 启动及设备检测耗时 ${Math.round(performance.now() - started)} 毫秒。`);
      setDevices(found);
      const online = found.filter(d => d.status === "device");
      found.filter(d => d.status !== "device").forEach(d => log(`${d.serial} · ${deviceStatus(d)}`));
      if (!online.length) {
        setStatus(found.length ? deviceStatus(found[0]) : "未检测到设备");
        setStage("idle");
      } else if (online.length > 1) {
        setStatus("请选择设备");
        setStage("choosing");
      } else {
        await loadList(scan, online[0].serial);
      }
    } catch (error) {
      if (!current.current?.stopped) {
        log(errorText(error));
        setStatus("设备检测失败");
      }
      setStage("idle");
    }
  }

  async function stop(scan = current.current, showStatus = true) {
    if (!scan) {
      stopRequested.current = true;
      setStage("stopping");
      return;
    }
    if (scan.stopped) return;
    scan.stopped = true;
    scan.resume?.();
    setStage("stopping");
    if (showStatus) setStatus("已停止扫描");
    try {
      await invoke("stop_scan", { scanId: scan.id });
    } catch (error) {
      log(errorText(error));
    } finally {
      if (stage === "choosing" && current.current === scan) setStage("idle");
    }
  }

  function chooseDevice(serial: string) {
    const scan = current.current;
    if (scan) {
      scan.started = performance.now();
      void loadList(scan, serial);
    }
  }

  function retry(entries: AppEntry[]) {
    const scan = current.current;
    if (!scan || scan.stopped || !entries.length) return;
    scan.started = performance.now();
    void readDetails(scan, entries, true);
  }

  const select = useCallback(async (app: AppEntry) => {
    const scan = current.current;
    if (!scan) return;
    const packageName = app.packageName;
    scan.selected = packageName;
    setSelected(packageName);
    setPreviewing(true);
    setPreview(null);
    setExported(null);
    setStatus("正在查询 APK 路径");
    try {
      const result = await invoke<Preview>("preview_paths", { scanId: scan.id, packageName });
      if (scan === current.current && scan.selected === packageName) {
        setPreview(result);
        setStatus(`找到 ${result.paths.length} 个 APK 文件 · ${formatSize(result.originalBytes)}`);
      }
    } catch (error) {
      log(errorText(error));
      setStatus("路径查询失败，请重新选择应用");
    } finally {
      setPreviewing(false);
    }
  }, [log]);

  async function exportSelected(options: ExportOptions) {
    const scan = current.current;
    if (!scan || !selected || !paths.length || exporting) return;
    scan.pause = new Promise<void>(resolve => { scan.resume = resolve; });
    setExporting(true);
    setExported(null);
    setStatus("正在导出应用");
    const progress = new Channel<ExportProgress>();
    let previous = "";
    progress.onmessage = info => {
      if (scan === current.current && scan.pause) {
        setPacking(info);
        if (previous !== info.message) {
          previous = info.message;
          log(info.message);
          setStatus(info.message);
        }
      }
    };
    try {
      const result = await invoke<ExportResult>("start_export", {
        scanId: scan.id, packageName: selected, options, progress,
      });
      setExported(result);
      if (preview && preview.paths.join("\n") !== result.remotePaths.join("\n")) {
        setPreview(null);
        log("设备分包列表已改变，请重新选择后再次导出。");
      }
      log(`原始 ${formatSize(result.originalBytes)} · 导出 ${formatSize(result.outputBytes)} · ${compressionSummary(result.originalBytes, result.outputBytes)}`);
      if (result.note) log(result.note);
      log(`导出完成：${result.outputFile}`);
      setStatus("导出完成");
    } catch (error) {
      log(errorText(error));
      setStatus("导出失败，详情见日志");
    } finally {
      scan.pause = null;
      scan.resume?.();
      scan.resume = undefined;
      setPacking(null);
      setExporting(false);
    }
  }

  return {
    stage, status, deviceInfo, userId, setUserId, devices, start, chooseDevice, stop, retry,
    query, updateQuery, apps, selectedApp, filtered, list, select, paths, preview, previewing, exporting, packing,
    exported, exportSelected, logs, log, bytes, hits, completed, failed, icons, activeNames,
    cacheSize, cleaning, clearCache, stopped: current.current?.stopped ?? false,
  };
}
