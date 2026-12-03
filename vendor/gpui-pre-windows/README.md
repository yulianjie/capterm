# GPUI Windows backend for CapTerm

This is `gpui-pre-windows` 0.3.11 from crates.io, based on Zed commit
`f816e1f9263e3a8ef63c4baaa02e1441ce1c6038`. The root Cargo manifest selects this
copy for the Windows backend. The upstream license is in [LICENSE-APACHE](LICENSE-APACHE).

CapTerm changes `directx_renderer.rs`, `window.rs`, and `events.rs` to allocate
path textures only when required and release them after resizing, on a frame
without paths, or after the path buffers have been idle for two seconds.
