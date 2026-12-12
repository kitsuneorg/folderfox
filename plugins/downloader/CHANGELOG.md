# Changelog of the Downloader plugin

The plugin is released apart from FolderFox, by the tag `plugin-downloader-v<version>`.
The section of a version becomes its release notes.
Earlier versions came with FolderFox, see its CHANGELOG.

## [0.4.2] - 2026-12-12

- **The browser gets the new extension after an update** without "Connect the browser": every call of the extension puts out the files of the new version, and the extension shows ↑ on its button and a note with a button to the extensions page, where one press of Reload loads them.
- **No warning in Chrome** about `background.scripts`: Chrome and Edge get a manifest without what only Firefox reads; Firefox loads its copy from the folder `browser-extension-firefox` next to `browser-extension`.

## [0.4.1] - 2026-12-12

- **Videos of sites with a service worker** (Fansly and other Angular sites) are found: such a site sends the player's requests through its own worker, and the browser tells them as belonging to no tab, so the list of the page stayed empty and the button sent only the page. They now count for the tabs of the site.
- **The best quality is taken** when a player loads one playlist per quality (`video_1080.m3u8`, `720p/index.m3u8`) instead of a master list.
- Fansly signs its videos with cookies: turn on "Send the cookies of the site too" in the extension and "Accept cookies from the browser" in the plugin's settings.

## [0.4.0] - 2026-12-12

- **Signed m3u8 playlists** (Fansly and other sites behind CloudFront) download: the signature of the playlist link is now added to every part, as the site's player does. Before, each part answered 403.
