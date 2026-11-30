# `BAREMETAL_NATIVE_CENSUS_ONCE`

`BAREMETAL_NATIVE_CENSUS_ONCE=1` (#128): on macOS, when the texture budget wants the submitted lists' names (`names_wanted`), the descriptor census (`keep_named`) runs at one submission a frame (the frame's `n mod s`-th, `s` the last frame's submission count) instead of at each; its names stay kept until the next census. A texture given up and named only by a submission between censuses is made again at the next census, not at its submission. Off by default.

## Measurement

Standalone performance is unmeasured.

[#454](https://github.com/BareMetalVI/BareMetalVI/pull/454) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
