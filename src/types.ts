export type BundleFormat = "apks" | "xapk";
export type Theme = "light" | "dark";

export interface Device {
  serial: string;
  status: string;
}

export interface InstalledApp {
  packageName: string;
  baseApkPath: string;
  versionCode: string | null;
}

export interface Presentation {
  background: string | null;
  iconDataUrl: string | null;
}

export interface AppEntry extends InstalledApp, Presentation {
  state: "pending" | "ready" | "failed";
}

export interface Catalog {
  serial: string;
  userId: number;
  apps: InstalledApp[];
  hasVersions: boolean;
  timing: {
    userMs: number | null;
    packagesMs: number;
    retryMs: number | null;
    parseMs: number;
  };
}

export interface CacheBatch {
  count: number;
  hits: (Presentation & { packageName: string })[];
  warnings: string[];
}

export interface Details extends Presentation {
  transferred: number;
  warning: string | null;
  notice: string | null;
}

export type Compression = "store" | "fast" | "standard" | "maximum";

export interface ExportOptions {
  outputDir: string;
  bundleFormat: BundleFormat;
  compression: Compression;
  keepSplits: boolean;
}

export interface Preview {
  paths: string[];
  sizes: number[];
  originalBytes: number;
}

export interface ExportProgress {
  message: string;
  completed: number;
  total: number;
}

export interface ExportResult {
  originalBytes: number;
  outputBytes: number;
  outputFile: string;
  packageDir: string;
  pulledFiles: string[];
  remotePaths: string[];
  note: string | null;
}
