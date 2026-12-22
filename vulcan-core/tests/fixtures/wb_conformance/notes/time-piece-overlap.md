---
type: correlation
schema: 1
canon: table
universe: welt
a: "[[Weltzeit]]"
b: "[[Nebenzeit]]"
pieces:
  - {on: a, to: {kind: exact, t: 100}, mapping: affine, rate: 1, offset: 0, key: p1}
  - {on: a, from: {kind: exact, t: 50}, mapping: affine, rate: 1, offset: 0, key: p2}
---
