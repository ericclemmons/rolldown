import assert from 'node:assert';

const entryA = await import('./dist/entry-a.js');
assert.strictEqual(entryA.a, 'a');

const entryB = await import('./dist/entry-b.js');
assert.strictEqual(entryB.b, 'b');
