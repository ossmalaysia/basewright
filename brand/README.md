# Basewright brand

The Basewright mark is an isometric stack of three slabs. A white capital B sits above a light-blue middle slab and a white base on a rounded blue tile (`#1848C4`).

| SVG | When to use it |
|---|---|
| `basewright-logo.svg` | The master for general use and standard raster icons |
| `basewright-logo-small.svg` | The blue-tile mark with a larger stack and wider gaps for 16 and 32 px favicons |
| `basewright-logo-white.svg` | The white-tile version with a blue stack, for light backgrounds |

Run `python3 brand/make_logo.py` from the repository root to regenerate all three SVGs.

| Copy | Size | Used by |
|---|---|---|
| `basewright-icon.png` | 1024 | Anywhere a PNG is needed (social posts, slides) |
| `ui/assets/icon.png` | 192 | The portal (sidebar, favicon, OAuth sign-in page); built into the program |
| `ui/assets/icon-512.png` | 512 | The web app manifest's large icon |
| `ui/assets/icon-maskable-512.png` | 512 | The web app manifest's maskable icon, with full-bleed blue and the stack inside the safe zone |
| `ui/assets/apple-touch-icon.png` | 180 | The portal's Apple home-screen icon |
| `ui/assets/badge.png` | 96 | The notification status-bar badge is the stack's solid white outer silhouette on a transparent background, tightly fitted to a square canvas |
| `site/public/icon.png` | 512 | basewright.ossmalaysia.com (header, favicon, apple-touch-icon) |
| `site/public/favicon.ico` | 16, 32 | basewright.ossmalaysia.com, for browsers that ask for `/favicon.ico` |
| `docs/images/icon.png` | 1024 | README and docs |
| `examples/sales-demo/public/icon.png` | 512 | The sales demo header and favicon |

The raster copies are rendered with PyMuPDF and Pillow. The favicon contains both sizes rendered from `basewright-logo-small.svg`.
