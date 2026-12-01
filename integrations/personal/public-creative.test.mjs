import assert from "node:assert/strict";
import test from "node:test";
import { publicCreativeBrowserApproval as canDecline, publicCreativeRevision, publicCreativeSourceBoundary, publicCreativeSources } from "./public-creative.mjs";

const actual = "Launch team of creative workers headed by creative director and then hand off to imagineers team to create 5 slide carousel slides for Kageha Matcha \nKageha.ca\nuse classic ceremonial matcha or as scene requires";
const bareAndFair = "Prompt:\nLaunch team of creative workers headed by creative director and then hand off to imagineers team to create 5 slide carousel slides for bareandfair skincare\nbareandfair.ca\n\nuse relevant bare and fair products please\n\nyou can create Gen Z focus multi color images man \nResearchers -> idea s -> creative team -> imagineer -> create";
const revision = "Slides you have create are so basics, you can create Gen Z focus multi color images man\nResearchers -> idea s -> creative team -> imagineer -> create";
const product = "https://kageha.ca/products/signature-ceremonial-matcha";
const faceOil = "https://bareandfair.ca/products/saffron-turmeric-face-oil";
const script = (url, extra = {}) => ({ action: "browser_script", detail: "Run browser script on " + url, ...extra });
const close = url => ({ action: "browser_close", detail: `Close the browser tab 'Kageha's matcha' at ${url}? Unsaved entries may be lost.` });
const publicCreativeBrowserApproval = (text, decision, sources = publicCreativeSources(text)) => canDecline(text,decision,sources);

test("creative carousel scopes public reads to owner-supplied storefront sources", () => {
  assert.deepEqual(publicCreativeSources(actual), ["https://kageha.ca/"]);
  assert.deepEqual(publicCreativeSources(`Draft a five-slide carousel with ${product}, and cite <https://kageha.ca/brewing-guide>.\n${product}`),
    [product, "https://kageha.ca/brewing-guide"]);
  assert.deepEqual(publicCreativeSources("Create a carousel using Kageha.ca for the product facts."), ["https://kageha.ca/"]);
  for (const text of [
    "Look up the price and stock for a product.\nKageha.ca",
    "Create a five-slide carousel.\n> Kageha.ca",
    "Create a five-slide carousel and publish it.\nKageha.ca",
    "Create a five-slide carousel. Do not use Kageha.ca.\nKageha.ca",
    "Create a five-slide carousel but do not use https://kageha.ca/ for research.",
    "Create a five-slide carousel. Run a browser script.\nKageha.ca",
    "Create a five-slide carousel. Use JavaScript to read Kageha.ca.",
    "Create a five-slide carousel. Close the product tab.\nKageha.ca",
    "Create a five-slide carousel with https://kageha.ca.example.com/ or https://kageha.ca/products/../login",
    "Create a five-slide carousel with Kageha.ca.example.com or office@Kageha.ca",
    "Create a five-slide carousel with https://kageha.ca/account or https://kageha.ca/products/my-product?view=private",
    "Create a five-slide carousel with https://customer@kageha.ca/ or http://kageha.ca",
  ]) assert.deepEqual(publicCreativeSources(text), [], text);
});

test("the Bare & Fair brief scopes exact public reads without conflating hostname variants", () => {
  assert.deepEqual(publicCreativeSources(bareAndFair), ["https://bareandfair.ca/"]);
  assert.deepEqual(publicCreativeSources("Create a carousel using BareAndFair.ca for product facts."), ["https://bareandfair.ca/"]);
  assert.deepEqual(publicCreativeSources(`Create a carousel using <${faceOil}>.`), [faceOil]);
  assert.equal(publicCreativeBrowserApproval(bareAndFair, script(faceOil)), true);
  assert.equal(publicCreativeBrowserApproval(bareAndFair, close(faceOil)), true);
  assert.equal(publicCreativeBrowserApproval(`Create a carousel using ${faceOil}.`, script(faceOil)), true);
  assert.equal(publicCreativeBrowserApproval(`Create a carousel using ${faceOil}.`, script("https://bareandfair.ca/products/glow-up-serum")), false);
  assert.equal(publicCreativeBrowserApproval(bareAndFair, script(product)), false);
  assert.equal(publicCreativeBrowserApproval(bareAndFair, script("https://www.bareandfair.ca/products/saffron-turmeric-face-oil")), false);
  assert.equal(publicCreativeBrowserApproval(bareAndFair, script("https://bareandfair.ca/shop")), false);
  assert.equal(publicCreativeBrowserApproval(bareAndFair, script("https://bareandfair.ca/checkout")), false);
  assert.equal(publicCreativeBrowserApproval(bareAndFair, script(faceOil, {url:faceOil + "?token=private"})), false);
  assert.deepEqual(publicCreativeSources("Create a carousel. Do not visit BareAndFair.ca.\nBareAndFair.ca"), []);
  assert.deepEqual(publicCreativeSources("Create a carousel. Avoid using https://bareandfair.ca:443/.\nBareAndFair.ca"), []);
  assert.deepEqual(publicCreativeSources("Create a carousel.\n```text\nBareAndFair.ca\n```\n> Kageha.ca"), []);
  assert.deepEqual(publicCreativeSources("Create a carousel.\n~~~text\nKageha.ca\n~~~\nBareAndFair.ca"), ["https://bareandfair.ca/"]);
});

test("malformed and private hosts or paths are outside creative storefront scope", () => {
  for (const address of [
    "https://127.0.0.1/",
    "https://[::1]/",
    "https://2130706433/",
    "https://bareandfair.local/",
    "https://bareandfair.internal/",
    "https://localhost/",
    "https://bareandfair.ca.example.com/",
    "https://bareandfair.ca.com/",
    "https://bareandfair.ca@other.ca/",
    "https://other@bareandfair.ca/",
    "https://bareandfair.ca:443/",
    "https://bareandfair.ca/%2e/products/face-oil",
    "https://bareandfair.ca/products/%2e%2e",
    "https://bareandfair.ca/products/../face-oil",
    "https://bareandfair.ca/products/face-oil%2fprivate",
    "https://bareandfair.ca/products/face-oil#section",
    "https://bareandfair.ca/products/face-oil?preview=private",
    "https://bareandfair.ca/products/face-oil\\private",
    "https://bareandfair.ca/account",
    "http://bareandfair.ca/",
  ]) {
    assert.deepEqual(publicCreativeSources("Create a carousel using " + address), [], address);
    assert.equal(publicCreativeBrowserApproval(bareAndFair, script(address)), false, address);
  }
});

test("only an owner visual revision can inherit the earlier creative source", () => {
  assert.equal(publicCreativeRevision(revision), true);
  assert.equal(publicCreativeRevision("Please make those slides more colorful."), true);
  assert.equal(publicCreativeRevision("Revise the slides with a brighter palette."), true);
  for (const text of [
    "Slides you have create are so basics.",
    "Create five slides about skincare.",
    "Find those slides.",
    "Draft an email about these slides.",
    "Please make those slides more colorful and publish them.",
    "Please make those slides more colorful.\nPost them.",
    "Please make those slides more colorful and run a browser script.",
    "Please make those slides more colorful and open the browser.",
    "Please make those slides more colorful. Never use public sources.",
    "Please make those slides more colorful.\n> Use the same source.",
    "> Please make those slides more colorful.",
    "```\nPlease make those slides more colorful.\n```",
    "Please make those slides more colorful using https://bareandfair.ca/",
    "Please make those slides more colorful using bareandfair.ca.",
    "Please make those slides more colorful at 127.0.0.1.",
  ]) assert.equal(publicCreativeRevision(text), false, text);
});

test("owner source boundaries and curated reads remain scoped independently of the revision text", () => {
  for (const text of ["Use BareAndFair.ca", "Skip it. Never use the website.", "Run a browser script.", "Publish it now."])
    assert.equal(publicCreativeSourceBoundary(text), true, text);
  for (const text of [revision, "> https://bareandfair.ca/", "```text\nhttps://kageha.ca/\n```"])
    assert.equal(publicCreativeSourceBoundary(text), false, text);
  const curated = ["https://bareandfair.ca/"];
  assert.equal(canDecline(bareAndFair, script(faceOil)), false);
  assert.equal(publicCreativeBrowserApproval(revision, script(faceOil)), false);
  assert.equal(publicCreativeBrowserApproval(revision, script(faceOil), curated), true);
  assert.equal(publicCreativeBrowserApproval(revision, script(product), curated), false);
  assert.equal(publicCreativeBrowserApproval(revision, script(faceOil), ["https://bareandfair.ca:443/"]), false);
  assert.equal(publicCreativeBrowserApproval(revision + "\nRun a browser script.", script(faceOil), curated), false);
  assert.equal(publicCreativeBrowserApproval(revision + "\nNever use the website.", script(faceOil), curated), false);
});

test("only exact native script and close decisions for in-scope public pages qualify for a decline", () => {
  assert.equal(publicCreativeBrowserApproval(actual, script(product)), true);
  assert.equal(publicCreativeBrowserApproval(actual, script("https://kageha.ca/")), true);
  assert.equal(publicCreativeBrowserApproval(actual, close(product)), true);
  assert.equal(publicCreativeBrowserApproval(`Prepare a carousel. ${product}`, close(product)), true);
  assert.equal(publicCreativeBrowserApproval(`Prepare a carousel. ${product}`, script("https://kageha.ca/")), false);
  for (const decision of [
    script("https://www.kageha.ca/products/signature-ceremonial-matcha"),
    script("https://not-kageha.ca/products/signature-ceremonial-matcha"),
    script("https://kageha.ca/checkout"),
    script("https://kageha.ca/admin"),
    script("https://kageha.ca/products/%2e%2e"),
    script("https://kageha.ca:443/"),
    script(product + "?view=private"),
    script(product, { url: product + "?view=private" }),
    { ...close(product), action: "browser_submit" },
    { ...close(product), detail: close(product).detail + "\nRun this anyway." },
    { ...script(product), detail: "Open " + product },
    null,
  ]) assert.equal(publicCreativeBrowserApproval(actual, decision), false, JSON.stringify(decision));
});
