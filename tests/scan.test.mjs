import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import ts from "typescript";

const source = await readFile(new URL("../src/scan.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2020 },
});
const { matchesQuery, nextApp, deviceStatus, compressionSummary, formatSize } = await import(
  "data:text/javascript;base64," + Buffer.from(outputText).toString("base64")
);

const rows = ["first", "music", "visible", "selected"].map(name => ({
  packageName: `org.example.${name}`,
  baseApkPath: `/data/app/~~token==/${name}/base.apk`,
  versionCode: null,
}));

test("优先读取选中、可见和搜索命中项，再按列表顺序读取", () => {
  const queue = new Map(rows.map(row => [row.packageName, row]));
  const visible = new Set([rows[2].packageName]);
  const take = () => nextApp(queue, rows[3].packageName, visible, "music");
  for (const expected of [...rows].reverse()) {
    assert.equal(take(), expected);
    assert.ok(queue.delete(expected.packageName));
  }
  assert.equal(take(), undefined);
});

test("仅按包名和路径搜索，不引用历史名称缓存", () => {
  const app = rows[1];
  assert.ok(matchesQuery(app, "example.music"));
  assert.ok(matchesQuery(app, "token=="));
  assert.equal(matchesQuery(app, "音乐"), false);
  assert.equal(matchesQuery({ ...app, label: "音乐播放器" }, "音乐"), false);
});

test("设备未授权和离线分别提示", () => {
  assert.match(deviceStatus({ status: "unauthorized" }), /允许 USB 调试/);
  assert.match(deviceStatus({ status: "offline" }), /离线/);
});

test("成品大小和压缩比例按实际字节数计算", () => {
  assert.equal(formatSize(1073741824), "1.00 GiB");
  assert.equal(compressionSummary(2048, 1024), "压缩后为原始的 50.0% · 节省 1 KiB");
  assert.match(compressionSummary(1024, 1025), /增加 1 B/);
  assert.equal(compressionSummary(1200, 1200), "大小不变");
  assert.throws(() => compressionSummary(0, 1));
});
