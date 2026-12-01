import assert from "node:assert/strict";
import test from "node:test";
import { videoDuration } from "./continuity.mjs";
import { savedSlidePositions } from "./phone-text.mjs";
import { instagramScreenshotMediaIntent } from "./topic-routing.mjs";

test("final-slide requests can use an exact screenshot without naming a different source", () => {
  for (const text of [
    "Give me the final slides",
    "Send the final slides from this carousel, please.",
    "Give me the final slides of the attached carousel.",
    "Can you send the finished carousel for that saved Instagram draft?",
    "For the pictured carousel, deliver the completed slides.",
  ]) assert.equal(instagramScreenshotMediaIntent(text), "slides", text);
});

test("explicit screenshot motion keeps the supplied slide and duration", () => {
  for (const text of [
    "Make a four-second video from slide two of this carousel",
    "Make a 4-second video from slide two of this carousel",
    "Make a four-second video from slide two",
  ]) {
    assert.equal(instagramScreenshotMediaIntent(text), "motion", text);
    assert.deepEqual(savedSlidePositions(text), [[2,2]], text);
    assert.equal(videoDuration(text), 4, text);
  }

  for (const text of [
    "Make a video from this carousel",
    "Animate slide 2 of this draft.",
    "Animate the second slide of that carousel.",
    "Convert these slides into a short video.",
  ]) assert.equal(instagramScreenshotMediaIntent(text), "motion", text);

  assert.deepEqual(savedSlidePositions("Animate slides two through four of this draft."), [[2,4]]);
  assert.equal(savedSlidePositions("Make a video from two slides of this carousel."), null);
  assert.equal(savedSlidePositions("Animate slide two hundred of this draft."), null);
});

test("an ordinal or range can select a slide of the referenced carousel without renaming it", () => {
  for (const [text,positions] of [
    ["Animate the second slide", [[2,2]]],
    ["Make a video from slides two through four", [[2,4]]],
    ["Render a clip from slide #3, please.", [[3,3]]],
  ]) {
    assert.equal(instagramScreenshotMediaIntent(text), "motion", text);
    assert.deepEqual(savedSlidePositions(text), positions, text);
  }
});

test("named sources, links, different media, plans and compound actions keep their own routes", () => {
  for (const text of [
    "Give me the final slides from the Spring carousel",
    "For the Spring carousel, give me the final slides from this carousel",
    "Give me the final slides from this carousel and publish them",
    "Give me the final slides from this draft: https://personal.example/personal/#instagram=other",
    "Give me the final video",
    "Give me the final ones",
    "Make a video",
    "Make a video from this slide",
    "Animate this slide",
    "Animate the slide",
    "Make a video from the second slide of the Spring carousel",
    "Make a video from slide two of the latest version",
    "What would a video from this carousel look like?",
    "Make a video plan from this carousel",
    "Make a video from this carousel after I approve it",
    "Make a video from this carousel and post it on Instagram",
    "Make a video from this carousel and regenerate the slides",
    "Make a video and post it from this carousel",
    "Animate this carousel using a different draft",
    "Animate this carousel using https://example.test/a.png",
  ]) assert.equal(instagramScreenshotMediaIntent(text), null, text);
});
