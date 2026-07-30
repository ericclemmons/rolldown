import assert from 'node:assert';

// The plain ESM entry keeps the wrap-all order plan non-empty while the on-demand
// plan stays empty (nothing is at risk and the interop-wrapped barrel is not
// order-wrap-eligible). Consumer-local carrier lowering must still run in both
// modes, or the barrel keeps its monolithic interop body against per-consumer
// leaf placement and the emitted chunks require each other in a startup cycle.
const entryA = await import('./dist/entry-a.js');
assert.strictEqual(entryA.a, 'a');

const entryB = await import('./dist/entry-b.js');
assert.strictEqual(entryB.b, 'b');

const entryC = await import('./dist/entry-c.js');
assert.strictEqual(entryC.c, 'side');
