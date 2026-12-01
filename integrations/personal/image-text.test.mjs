import assert from "node:assert/strict";
import { test } from "node:test";
import sharp from "sharp";
import { imageText } from "./image-text.mjs";

test("the local image reader recovers a small caption from a compressed screenshot", {
  skip: process.platform !== "darwin",
}, async () => {
  const screenshot = await sharp(Buffer.from(`<svg width="580" height="320">
    <rect width="580" height="320" fill="#18181a"/>
    <rect x="110" y="62" width="365" height="120" rx="9" fill="#fff"/>
    <text x="125" y="155" font-family="Helvetica" font-size="15" fill="#111">Clumps trying to ruin the plot?</text>
  </svg>`)).jpeg({quality: 78}).toBuffer();
  const lines = await imageText(screenshot);
  assert(lines.some(line => line.includes("Clumps trying to ruin the plot")), JSON.stringify(lines));
});

test("the image reader ignores empty, malformed, and oversized inputs", async () => {
  assert.deepEqual(await imageText(Buffer.alloc(0)), []);
  assert.deepEqual(await imageText(Buffer.from("Malformed JPEG")), []);
  assert.deepEqual(await imageText(Buffer.alloc(8 * 1024 * 1024 + 1)), []);
});
