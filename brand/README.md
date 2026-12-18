# Basewright brand

The Basewright logo in `basewright-logo.svg` shows a stepped stack of white bricks (`#FFFFFF`) on a wide base, with one light-blue brick (`#6599FE`) on a rounded blue tile (`#1848C4`).
Every other copy is rendered from it, so change the SVG first and render again.

| Copy | Size | Used by |
|---|---|---|
| `basewright-icon.png` | 1024 | Anywhere a PNG is needed (social posts, slides) |
| `ui/assets/icon.png` | 192 | The portal (sidebar, favicon, OAuth sign-in page); built into the program |
| `ui/assets/icon-512.png` | 512 | The web app manifest's large icon |
| `ui/assets/icon-maskable-512.png` | 512 | The web app manifest's maskable icon, with a full-bleed tile colour |
| `ui/assets/apple-touch-icon.png` | 180 | The portal's Apple home-screen icon |
| `ui/assets/badge.png` | 96 | The notification status-bar badge uses the bricks in white on a transparent background, tightly fitted to a square canvas |
| `site/public/icon.png` | 512 | basewright.ossmalaysia.com (header, favicon, apple-touch-icon) |
| `site/public/favicon.ico` | 32 | basewright.ossmalaysia.com, for browsers that ask for `/favicon.ico` |
| `docs/images/icon.png` | 1024 | README and docs |
| `examples/sales-demo/public/icon.png` | 512 | The sales demo header and favicon |

These copies were rendered with PyMuPDF and Pillow. The favicon wraps the 32px render in an ICO file.
