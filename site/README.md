# The website

A first page that takes an encrypted chat apart, and six pages to read. The first one runs the key exchange from [the design](../docs/DESIGN.md) in the
visitor's browser, and every plate in its scenes is one byte of the result.

    npm ci
    npm run build     # fills dist/, a folder that any web server can hand out as it is
    npm test          # the protocol against the app's test vectors, then every control on the page, then what search engines get
    npm run stills    # draws the pictures for loading and for browsers without WebGL2
    npm run share     # draws the pictures that show when someone sends a link

| File | What it does |
|---|---|
| `src/olm3.js` | Olm version 3 in JavaScript, for showing. It isn't the app's code and shouldn't protect anything |
| `src/plates.js` | Which plate is which byte |
| `src/layers.js` | Where the plates go in each scene, the camera and the light |
| `src/shaders.js`, `src/world.js`, `src/gl.js` | Drawing, straight on WebGL2, without a 3D library |
| `src/main.js` | Scrolling, the controls, sound |
| `src/pages/` | The pages to read. Each starts with its title, description and picture |
| `src/read.css` | How those look |
| `pages.mjs` | Puts them together, with structured data, `sitemap.xml`, `robots.txt` and `llms.txt` |
| `test/still.mjs` | Draws one moment of a scene into a file, without a browser |

All words are in the HTML, so everything can be read without scripts. The address goes into the build:

    SITE_URL=https://example.org/ npm run build

What the pages say has to match the readme and [CLAIMS.md](../docs/CLAIMS.md). Links into the source point at one commit,
so their line numbers stay right. When a number or a limit changes, change it here too, `src/llms.md` included. The pages carry the day they were last checked (`CHANGED` in `pages.mjs`): move it only after
checking the facts again, above all what other messengers do.

The font is Schibsted Grotesk, under the SIL Open Font License (`src/grotesk-OFL.txt`).
