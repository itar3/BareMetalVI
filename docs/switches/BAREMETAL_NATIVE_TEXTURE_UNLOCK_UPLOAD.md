# `BAREMETAL_NATIVE_TEXTURE_UNLOCK_UPLOAD`

`BAREMETAL_NATIVE_TEXTURE_UNLOCK_UPLOAD=1`: on macOS, a submission's synced textures are staged under `TITLE` (metadata, hot/blank lists, the scanner's baseline) and their `replaceRegion` uploads run after it is let go (`Title::stage_texture_uploads`, #128); held queue work is not pumped until they finish. Off by default (uploads inside `sync_apply`, under `hold_sync`).

## Measurement

Standalone performance is unmeasured.

[#458](https://github.com/BareMetalVI/BareMetalVI/pull/458) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
