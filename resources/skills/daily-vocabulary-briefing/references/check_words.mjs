import { readFileSync } from 'node:fs';

function headwords(words) {
  if (!Array.isArray(words) || words.length !== 10) {
    throw new Error('Each edition needs exactly ten words');
  }
  const normalized = new Set();
  for (const word of words) {
    if (typeof word !== 'string') {
      throw new Error('Headwords must be text');
    }
    const key = word.normalize('NFKC').toLowerCase()
      .replaceAll('ß', 'ss').replaceAll('ς', 'σ')
      .replace(/\p{White_Space}+/gu, ' ').trim();
    if (!/\p{Letter}/u.test(key)) {
      throw new Error('Every headword needs a letter');
    }
    if (normalized.has(key)) {
      throw new Error(`Duplicate headword: ${key}`);
    }
    normalized.add(key);
  }
  return normalized;
}

try {
  const path = process.argv[2];
  if (!path) {
    throw new Error('Usage: node check_words.mjs <input.json>');
  }
  const { edition, words, previous } = JSON.parse(readFileSync(path, 'utf8'));
  if (edition !== 'morning' && edition !== 'evening') {
    throw new Error('Edition must be morning or evening');
  }
  const current = headwords(words);
  if (!Array.isArray(previous) || previous.length > 3) {
    throw new Error('Supply up to three previous word lists');
  }
  if (edition === 'evening' && previous.length !== 3) {
    throw new Error('Evening requires three previous word lists');
  }
  const excluded = new Set(previous.flatMap((list) => [...headwords(list)]));
  const repeats = [...current].filter((word) => excluded.has(word)).sort();
  if (repeats.length) {
    throw new Error(`Repeated headwords: ${repeats.join(', ')}`);
  }
  console.log(`Verified ten distinct words against ${previous.length} previous editions`);
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
