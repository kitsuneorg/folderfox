# Changelog of the Downloader plugin

The plugin is released apart from FolderFox, by the tag `plugin-downloader-v<version>`.
The section of a version becomes its release notes.
Earlier versions came with FolderFox, see its CHANGELOG.

## [0.4.0] - 2026-12-12

- **Signed m3u8 playlists** (Fansly and other sites behind CloudFront) download: the signature of the playlist link is now added to every part, as the site's player does. Before, each part answered 403.
