import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { gunzipSync } from "node:zlib";

const source = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/models";
const files = {
  "zh.tzf": "77e634e6b16298862169df056b9f279dc9d4fd13f982eccc4f690c86a35e1bdd",
  "silero_vad.onnx": "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31",
};

for (const [name, digest] of Object.entries(files)) {
  const path = new URL(`./tinyasr/${name}`, import.meta.url);
  const cached = existsSync(path);
  let data;
  if (cached) {
    data = readFileSync(path);
  } else {
    const response = await fetch(`${source}/${name}.gz`);
    if (!response.ok) throw new Error(`${name}: HTTP ${response.status}`);
    data = gunzipSync(await response.arrayBuffer());
  }
  if (createHash("sha256").update(data).digest("hex") !== digest) {
    throw new Error(`TinyASR SHA-256 mismatch: ${name}`);
  }
  if (!cached) writeFileSync(path, data);
}
