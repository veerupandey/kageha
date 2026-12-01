import assert from "node:assert/strict";
import test from "node:test";
import { instagramScreenshotIntent } from "./instagram-assets.mjs";

test("a screenshot can identify a saved draft by itself or with a short reference", () => {
  for (const text of ["", "This one!", "That's the one", "Here it is.", "That same carousel, please.", "Yes I am talking about that slides you created"]) {
    assert.equal(instagramScreenshotIntent(text), "reference", text);
  }
});

test("a deictic screenshot lookup does not turn into a caption edit or a generic status request", () => {
  for (const text of [
    "Did you find this?",
    "Have you found that saved Instagram draft yet?",
    "Could you pull up this one, please?",
    "Open it again.",
    "This one. Did you find it?",
  ]) assert.equal(instagramScreenshotIntent(text), "lookup", text);

  for (const text of [
    "Did you find anything?",
    "Did you finish this?",
    "What's the status of this?",
    "Did you find the holiday draft?",
    "Did you find that other draft?",
    "Did you find this or the newer carousel?",
    "Did you find this? Please post it.",
    "Did you find this? Send me the slides.",
    "Did you find this? https://example.test/draft",
  ]) assert.equal(instagramScreenshotIntent(text), null, text);
});

test("an attachment with a direct caption edit keeps the owner's intended operation", () => {
  for (const text of [
    "Edit the caption.",
    "Edit the caption for this one.",
    "This one. Please make the caption punchier.",
    "This one please make the caption punchier",
    "Yes, that same carousel. Can you shorten its caption?",
    "Please edit this Instagram draft’s caption.",
    "Make the caption punchier for this saved Instagram draft.",
    "Change the caption for the attached draft to ‘Clump check. Smooth matcha only.’",
    "Update the caption to say ‘Posted with care’. Please do not publish it.",
  ]) assert.equal(instagramScreenshotIntent(text), "edit", text);
});

test("unrelated images, distinct targets, links, and compound actions stay on their existing routes", () => {
  for (const text of [
    "Describe this screenshot",
    "What do the slides say?",
    "This one is the packaging reference.",
    "Edit the captions on the other drafts.",
    "Edit the caption for my summer carousel.",
    "Please make the caption punchier on my summer carousel.",
    "Please make the caption shorter for the latest post.",
    "Change the caption of this one. Use https://example.test as the reference.",
    "This one. Edit the caption then update the images.",
    "Make the caption punchier and post it.",
    "Make the caption punchier & post it.",
    "Please edit this Instagram draft’s caption, then send it to Taylor.",
  ]) assert.equal(instagramScreenshotIntent(text), null, text);
});
