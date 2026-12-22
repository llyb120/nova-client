import assert from "node:assert/strict";
import { build } from "esbuild";

const result = await build({
  stdin: {
    contents: `export { clipboardFiles, extractTransferFiles, hasDataTransferFiles, MAX_ATTACHMENT_BYTES } from './src/pasteAttachments';`,
    resolveDir: process.cwd(),
    loader: "ts",
  },
  bundle: true,
  write: false,
  format: "esm",
  platform: "neutral",
});
const { clipboardFiles, extractTransferFiles, hasDataTransferFiles, MAX_ATTACHMENT_BYTES } = await import(
  `data:text/javascript;base64,${Buffer.from(result.outputFiles[0].text).toString("base64")}`
);

const file = (name, type, size = 1024) => ({ name, type, size });
const item = (value, isDirectory = false) => ({
  kind: value === null && !isDirectory ? "string" : "file",
  getAsFile: () => value,
  ...(isDirectory ? { webkitGetAsEntry: () => ({ isDirectory: true }) } : {}),
});

const image = file("a.png", "image/png");
const document = file("b.pdf", "application/pdf");
let pasted = clipboardFiles([item(image), item(document)]);
assert.deepEqual(pasted.files, [image, document], "Ctrl+V 的非图片文件同样成为附件");
assert.equal(pasted.oversized, 0);

const exact = file("edge.bin", "", MAX_ATTACHMENT_BYTES);
pasted = clipboardFiles([item(file("big.zip", "application/zip", MAX_ATTACHMENT_BYTES + 1)), item(exact)]);
assert.deepEqual(pasted.files, [exact], "上限内的文件保留");
assert.equal(pasted.oversized, 1, "超限文件只计数，不读进内存");

pasted = clipboardFiles([item(null), item(null)]);
assert.equal(pasted.files.length, 0);
assert.equal(pasted.oversized, 0, "纯文本粘贴和拿不到 File 的项不拦截");

// DataTransferItemList 是 ArrayLike：直接传，不必先展开成数组。
const list = { length: 2, 0: item(document), 1: item(image) };
assert.deepEqual(clipboardFiles(list).files, [document, image]);

// hasDataTransferFiles: 仅在含 Files / file item / FileList 时返回 true，不拦截文本拖拽或内部拖拽。
assert.equal(hasDataTransferFiles(null), false);
assert.equal(hasDataTransferFiles({ types: ["text/plain", "text/html"], items: [item(null)], files: [] }), false);
assert.equal(hasDataTransferFiles({ types: ["Files"], items: [], files: [] }), true);
assert.equal(hasDataTransferFiles({ types: [], items: [item(image)], files: [] }), true);
assert.equal(hasDataTransferFiles({ types: [], items: [], files: [image] }), true);

// extractTransferFiles: 优先 items，不与 files 重复；items 为空时回退 files；识别文件夹与超大文件。
let extracted = extractTransferFiles({
  items: [item(image), item(null), item(file("folder", "", 0), true)],
  files: [image],
});
assert.deepEqual(extracted.files, [image], "同时存在 items 和 files 时不得重复添加");
assert.equal(extracted.directories, 1, "拖入目录单独计数并拒绝");
assert.equal(extracted.oversized, 0);

const bigFile = file("huge.mov", "video/quicktime", MAX_ATTACHMENT_BYTES + 10);
extracted = extractTransferFiles({ items: [], files: [image, bigFile, document] });
assert.deepEqual(extracted.files, [image, document], "items 为空时从 files 回退读取多文件");
assert.equal(extracted.oversized, 1);
assert.equal(extracted.directories, 0);

console.log("Paste and transfer attachment checks passed (items/files fallback, dedup, 20MB limit, directories, non-file drags).");
