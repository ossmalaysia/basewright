# Basewright brand

The Basewright logo in `basewright-logo.svg` is a geometric B with a solid upright, two stacked bowls, and a light-blue middle bar on a rounded tile.
Every other copy is rendered from it, so change the SVG first and render again.

| Copy | Size | Used by |
|---|---|---|
| `basewright-icon.png` | 1024 | Anywhere a PNG is needed (social posts, slides) |
| `ui/assets/icon.png` | 192 | The portal (sidebar, favicon, OAuth sign-in page); built into the program |
| `ui/assets/icon-512.png` | 512 | The web app manifest's large icon |
| `ui/assets/icon-maskable-512.png` | 512 | The web app manifest's maskable icon, with a full-bleed tile colour |
| `ui/assets/apple-touch-icon.png` | 180 | The portal's Apple home-screen icon |
| `ui/assets/badge.png` | 96 | The notification status-bar badge uses the white B glyph on transparency, tightly fitted to a square canvas |
| `site/public/icon.png` | 512 | basewright.ossmalaysia.com (header, favicon, apple-touch-icon) |
| `site/public/favicon.ico` | 32 | basewright.ossmalaysia.com, for browsers that ask for `/favicon.ico` |
| `docs/images/icon.png` | 1024 | README and docs |
| `examples/sales-demo/public/icon.png` | 512 | The sales demo header and favicon |

The tile is `#1848C4`, the middle bar is `#6599FE`, and the rest of the B is `#FFFFFF`.

These copies were rendered with PyMuPDF. The favicon wraps the 32px render in an ICO file.
