# Test data layout

```text
generated/recipes/     reproducible, human-reviewable vector descriptions
generated/streams/     small redistributable project-generated streams
generated/malformed/   small negative fixtures
manifests/              source, tool, digest, layout, and expected-result records
expected/               small expected traces/hashes
restricted/             gitignored ISO or otherwise restricted inserts
oracle-cache/           disposable decoded output; gitignored
commercial/             owned-disc material; gitignored and never used in CI
```

The first generated cases should cover DC-only gray, independent Y/Cb/Cr values,
DC prediction across macroblocks, predictor reset across slices, sparse AC and
zigzag positions, EOB and escape values, macroblock quantizer changes, visible
cropping, consecutive pictures, and truncation at every syntax boundary.

Every valid stream is fed whole, one byte at a time, at every start-code split,
and through deterministic randomized chunk partitions. All modes must produce
the same ordered events and visible-plane hashes.
