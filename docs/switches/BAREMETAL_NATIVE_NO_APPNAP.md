# `BAREMETAL_NATIVE_NO_APPNAP`

`BAREMETAL_NATIVE_NO_APPNAP=1`: on macOS, the windowed title holds a user-initiated, latency-critical `NSProcessInfo` activity (idle system sleep allowed) from window open to exit, so App Nap does not throttle it when the window is covered or in the background (`window.rs`, `GameActivity`). Off by default: it can raise background power use.

## Measurement

The fork observed 0.8 FPS and 3.2 FPS while the window was in the background. The comparison was uncontrolled.

[#447](https://github.com/BareMetalVI/BareMetalVI/pull/447) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
