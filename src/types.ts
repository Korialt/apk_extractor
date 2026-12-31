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
  label: string | null;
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
  hasAapt: boolean;
}

export interface CacheBatch {
  count: number;
  hits: (Presentation & { packageName: string })[];
  warnings: string[];
}

export interface Details extends Presentation {
  transferred: number;
  warning: string | null;
}

export interface ExportResult {
  outputFile: string;
  packageDir: string;
  pulledFiles: string[];
  remotePaths: string[];
  note: string | null;
}
