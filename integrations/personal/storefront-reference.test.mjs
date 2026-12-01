import assert from "node:assert/strict";
import test from "node:test";
import { changesSavedProduct, pendingProductQuestion, pendingProductReference, savedProductReference } from "./storefront-reference.mjs";

const parse = text => {
  const result = savedProductReference(text);
  return result?.source ? {...result,source:result.source.href} : result;
};
const expected = (extra = {}) => ({subject:"tin",title:null,source:null,standalone:true,fresh:false,...extra});

test("a pending product photo accepts a bare source without losing the named product", () => {
  const ask = "Could you send the original Signature Ceremonial tin photo so I can preserve the preview?";
  assert.deepEqual(pendingProductQuestion(ask),{subject:"tin",title:"Signature Ceremonial"});
  assert.equal(pendingProductReference(ask,"Kageha.ca.")?.source.href,"https://kageha.ca/");
  assert.equal(pendingProductReference(ask,"Use the tin you already have")?.title,"Signature Ceremonial");
  for (const question of [
    "Can you send the original tin photo and the preview?",
    "Can you approve this payment and upload the tin photo?",
    "Can you describe the tin photo?",
    "> Could you send the tin photo?",
  ]) assert.equal(pendingProductReference(question,"Kageha.ca"),null,question);
  assert.equal(pendingProductReference(ask,"https://Kageha.ca@other.example/"),null);
});

test("ordinary reference instructions retain the exact owner-supplied identity", () => {
  assert.deepEqual(parse("Use the tin photo from Kageha.ca."),expected({source:"https://kageha.ca/"}));
  assert.deepEqual(parse("Use the tin photo you already have."),expected());
  assert.deepEqual(parse("Use the tin you already have"),expected());
  assert.deepEqual(parse("Please use the saved photo of the tin."),expected());
  assert.deepEqual(parse('Use the official "Acme Co. Signature Ceremonial" tin photo from https://kageha.ca/products/Tin?variant=Rose.'),
    expected({title:"Acme Co. Signature Ceremonial",source:"https://kageha.ca/products/Tin?variant=Rose"}));
  assert.deepEqual(parse("Animate the second slide, then use the saved official “Ceremonial” tin photo from matcha.example/store as a packaging reference only."),
    expected({title:"Ceremonial",source:"https://matcha.example/store",standalone:false}));
});

test("source parsing never guesses an origin or discards variant paths", () => {
  for (const source of ["http://kageha.ca", "https://name@kageha.ca/", "kageha.ca@other.example", "https://kageha.ca:443/",
    "https://kageha.ca:8443/", "https://kageha.ca/#other", "localhost", "https://dev.local/", "127.0.0.1", "https://127.0.0.1/",
    "https://[::1]/", "the storefront we discussed"]) {
    assert.equal(parse("Use the tin photo from " + source),null,source);
  }
  for (const source of ["fake-kageha.ca", "kageha.ca.other.example", "www.kageha.ca"]) {
    const result = savedProductReference("Use the tin photo from " + source);
    assert.equal(result.source.hostname,source);
    assert.notEqual(result.source.origin,"https://kageha.ca");
  }
  assert.equal(savedProductReference("Use the tin photo from kageha.ca/products/packshot?q=ALT%2F01").source.pathname,"/products/packshot");
  assert.equal(savedProductReference("Use the tin photo from kageha.ca/products/packshot?q=ALT%2F01").source.search,"?q=ALT%2F01");
});

test("only active owner clauses supply a reference and competing clauses ask once", () => {
  const conflict = {ambiguous:true,standalone:false};
  assert.equal(parse("> Previously discussed. Use the tin photo from Kageha.ca."),null);
  assert.equal(parse('```text\nUse the tin photo from Kageha.ca.\n```'),null);
  assert.deepEqual(parse("> Earlier draft. Use the whisk photo from elsewhere.example.\nUse the tin you already have."),expected());
  assert.equal(parse("Do not use the tin photo from Kageha.ca."),null);
  assert.deepEqual(parse("Do not use the tin photo from Kageha.ca. Use the tin you already have."),conflict);
  assert.deepEqual(parse("Use the tin photo from Kageha.ca and use the whisk photo from Kageha.ca."),conflict);
  assert.deepEqual(parse("Use the tin photo from Kageha.ca. Use the tin photo from https://user@other.example/."),conflict);
  assert.deepEqual(parse("Do not use a voiceover. Use the tin you already have."),expected({standalone:false}));
  for (const text of ["Use the approved preview you already have.", "Use the same bowl and whisk across the slides.",
    "Create a photo of the tin.", "Use the tin photo.", "Use the approved image in the final slide.",
    "I heard someone say use the tin photo from kageha.ca."]) assert.equal(parse(text),null,text);
});

test("a newer product instruction invalidates inheritance without invalidating scene-only edits", () => {
  assert.deepEqual(parse("Use a different tin."),expected({fresh:true}));
  assert.deepEqual(parse("Use the latest tin photo from Kageha.ca."),expected({fresh:true,source:"https://kageha.ca/"}));
  for (const text of ["Use a different tin.", "Switch to the Classic Ceremonial tin.", "Replace the tin photo.",
    "Actually, use the charcoal variant for the official product photo.", "Use SKU BLACK-73 for the official product photo.",
    "Use the updated product photo.", "Do not use the saved tin."]) assert.equal(changesSavedProduct(text,"tin"),true,text);
  for (const text of ["Update the preview with the tin on the right.", "Update the shot of the tin.", "Change the bowl beside the tin.",
    "Use the same tin photo from Kageha.ca/products/new.", "> Updated copy. Switch to Classic Ceremonial tin.",
    "Use the latest whisk photo from Kageha.ca."]) assert.equal(changesSavedProduct(text,"tin"),false,text);
});
