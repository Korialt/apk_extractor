import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import ts from "typescript";

const source = await readFile(new URL("../src/scan.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2020 },
});
const { matchesQuery, nextApp, deviceStatus } = await import(
  "data:text/javascript;base64," + Buffer.from(outputText).toString("base64")
);

const rows = ["first", "music", "visible", "selected"].map(name => ({
  packageName: `org.example.${name}`,
  baseApkPath: `/data/app/~~token==/${name}/base.apk`,
  label: null,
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

test("名称补全前可以搜索包名和路径，补全后可按名称匹配", () => {
  const app = rows[1];
  assert.ok(matchesQuery(app, "example.music"));
  assert.ok(matchesQuery(app, "token=="));
  assert.equal(matchesQuery(app, "音乐"), false);
  assert.ok(matchesQuery({ ...app, label: "音乐播放器" }, "音乐"));
});

test("设备未授权和离线分别提示", () => {
  assert.match(deviceStatus({ status: "unauthorized" }), /允许 USB 调试/);
  assert.match(deviceStatus({ status: "offline" }), /离线/);
});
