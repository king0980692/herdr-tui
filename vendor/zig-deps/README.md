# Zig release build dependencies

`translate-c.tar.gz` is the Zig package for [translate-c at `4e879eb8`](https://codeberg.org/vancluever/translate-c/src/commit/4e879eb8aba615de112eabd1231ea6e01920cead) from a previously populated Zig cache. Its archive includes the upstream license. The fork's release jobs seed the cache using `zig fetch` and compare the computed package hash with the hash pinned by vendored libghostty-vt and the companion hc.

The two builds request `translate_c-0.0.0-Q_BUWhVNBwDOEcIqub4VFPJPB6D9dgwzUMHTX5KWr8Xr`. Codeberg timed out or returned HTTP 504 on both Linux and Windows runners during repeated release attempts. Remove the archive and seeding steps when neither release build requires this package pin.
