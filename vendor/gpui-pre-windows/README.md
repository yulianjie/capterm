# GPUI Windows backend for CapTerm

This is `gpui-pre-windows` 0.3.11 from crates.io, based on Zed commit
`f816e1f9263e3a8ef63c4baaa02e1441ce1c6038`. The root Cargo manifest selects this
copy for the Windows backend. The upstream license is in [LICENSE-APACHE](LICENSE-APACHE).

CapTerm changes `directx_renderer.rs`, `window.rs`, and `events.rs` to allocate
path textures only when required and release them after resizing, on a frame
without paths, or after the path buffers have been idle for two seconds.

CapTerm also lowers native memory in three more places:

- `direct_write.rs`: fonts registered from memory are referenced in place. The owner object that
  `CreateInMemoryFontFileReference` receives keeps the bytes alive; without one DirectWrite copies
  the data (about 37 MB for the two bundled CJK fonts). The color-glyph (emoji) pipeline is created
  by the first color glyph instead of at startup.
- `directx_atlas.rs`: the first texture of each atlas kind is 256 KiB (512x512 R8, 256x256 for
  4-byte pixels) instead of 1024x1024, which saves 6 MB of write-combined driver memory in an
  almost idle window. More pages of the same size are added when one is full.
- `directx_renderer.rs`: render pipelines are created when the first batch needs them.
