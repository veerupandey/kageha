import assert from "node:assert/strict";
import test from "node:test";
import sharp from "sharp";
import { mediaLimit } from "./message-media.mjs";
import { fetchOfficialProductPhoto, matchOfficialProductPhoto } from "./official-product-photo.mjs";

const product = {
  brand: "Kageha",
  product: "Signature Ceremonial Matcha",
  aliases: ["Signature Ceremonial"],
  productUrl: "https://kageha.ca/products/signature-ceremonial-matcha",
  imageUrl: "https://kageha.ca/cdn/shop/files/signature-ceremonial.jpg?v=2",
  filename: "kageha-signature-ceremonial-official.jpg",
};
const workText = "Concept is good, keep down woman and setup consistent, use kageha matcha signature ceremonial tin, now you are just showing picture\nCan we do modern holiday slides?\nAgree";
const question = "I’ve made a preview of the modern bowl and setup. The earlier slide has only a small embedded picture of the tin; do you have the original Signature Ceremonial product photo, or a link to it, so I can place the actual packaging on the finished slides?";
const match = (overrides = {}) => matchOfficialProductPhoto({ catalog: [product], question, workText, ...overrides });

test("the exact live missing-photo question matches the owner’s established slide work", () => {
  assert.equal(match(), product);
  assert.equal(match({ workText: "Please make the slides with the Signature Ceremonial tin from kageha.ca." }), product);
});

test("a different or ambiguous product and unrelated or owner-only questions fall through", () => {
  assert.equal(match({ workText: "Agree" }), null);
  assert.equal(match({ workText: "Email the ingredients for Kageha Signature Ceremonial." }), null);
  assert.equal(match({ workText: "Slides for Signature Ceremonial from fake-kageha.ca." }), null);
  assert.equal(match({ workText: "Slides for Signature Ceremonial from kageha.ca.example.org." }), null);
  assert.equal(match({ workText: workText + "\nDo not use the public website. I can send the photo." }), null);
  assert.equal(match({ question: "Could you send the original Kageha Everyday Matcha product photo?" }), null);
  assert.equal(match({ question: "May I use the official Signature Ceremonial product photo?" }), null);
  assert.equal(match({ question: "Do you have the original payment receipt with the Signature Ceremonial product name?" }), null);
  assert.equal(match({ question: "Do you have the original bowl photo so I can place it alongside the Signature Ceremonial tin?" }), null);
  assert.equal(match({ question: "Do you have the original bowl photo? I want to place it alongside the Signature Ceremonial tin." }), null);
  assert.equal(match({ catalog: [product, { ...product, product: "Signature Ceremonial Reserve" }] }), null);
  assert.equal(match({ catalog: [{ ...product, brand: undefined }] }), null);
});

test("only same-origin HTTPS sources from the configured catalog can be fetched", async () => {
  for (const imageUrl of [
    "https://another.example/photo.jpg",
    "http://kageha.ca/photo.jpg",
    "https://secret@kageha.ca/photo.jpg",
    "https://kageha.ca:8080/photo.jpg",
    "https://kageha.ca/photo.jpg#wrong-variant",
  ]) {
    const malformed = { ...product, imageUrl };
    let fetchCalled = false;
    assert.equal(match({ catalog: [malformed] }), null);
    assert.equal(await fetchOfficialProductPhoto(malformed, { fetchImpl: () => { fetchCalled = true; } }), null);
    assert.equal(fetchCalled, false, imageUrl);
  }
});

const jpeg = await sharp({ create: { width: 3, height: 2, channels: 3, background: "white" } }).jpeg().toBuffer();

test("the download preserves the registered photo bytes and uses truthful headers without redirects", async () => {
  let calls = 0;
  const result = await fetchOfficialProductPhoto(product, {
    fetchImpl: async (url, options) => {
      calls++;
      assert.equal(url, product.imageUrl);
      assert.equal(options.redirect, "error");
      assert.equal(options.headers["user-agent"], "KagehaPersonal/1.0");
      assert.equal(options.headers.referer, "https://kageha.ca/");
      assert.match(options.headers.accept, /image\/jpeg/);
      assert.ok(options.signal instanceof AbortSignal);
      return new Response(jpeg, { headers: { "content-type": "image/jpeg", "content-length": String(jpeg.length) } });
    },
  });
  assert.equal(calls, 1);
  assert.equal(result.sourceUrl, product.imageUrl);
  assert.equal(result.filename, product.filename);
  assert.equal(result.blob.type, "image/jpeg");
  assert.deepEqual(Buffer.from(await result.blob.arrayBuffer()), jpeg);
});

test("unavailable, redirected, oversized, and mislabeled downloads fall through", async () => {
  const outcomes = [
    () => { throw new Error("Network unavailable"); },
    () => Response.redirect("https://another.example/photo.jpg"),
    () => new Response(jpeg, { status: 404, headers: { "content-type": "image/jpeg" } }),
    () => new Response(jpeg, { headers: { "content-type": "image/jpeg", "content-length": String(mediaLimit + 1) } }),
    () => new Response(jpeg, { headers: { "content-type": "image/png" } }),
    () => new Response(Buffer.from([0xff, 0xd8, 0xff, 0xd9]), { headers: { "content-type": "image/jpeg" } }),
    () => new Response("<html>Promo</html>", { headers: { "content-type": "text/html" } }),
  ];
  for (const fetchImpl of outcomes) assert.equal(await fetchOfficialProductPhoto(product, { fetchImpl }), null);

  let cancelled = false;
  const chunk = Buffer.alloc(1024 * 1024);
  const stream = new ReadableStream({
    pull(controller) { controller.enqueue(chunk); },
    cancel() { cancelled = true; },
  });
  const fetchImpl = async () => new Response(stream, { headers: { "content-type": "image/jpeg" } });
  assert.equal(await fetchOfficialProductPhoto(product, { fetchImpl }), null);
  assert.equal(cancelled, true);
});
