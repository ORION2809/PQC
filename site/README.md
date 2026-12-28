# The website

One page that takes an encrypted chat apart. It runs the key exchange from [the design](../docs/DESIGN.md) in the
visitor's browser, and every plate in its scenes is one byte of the result.

    npm ci
    npm run build     # fills dist/, a folder that any web server can hand out as it is
    npm test          # the protocol against the app's test vectors, then every control on the page
    npm run stills    # draws the pictures for loading and for browsers without WebGL2

| File | What it does |
|---|---|
| `src/olm3.js` | Olm version 3 in JavaScript, for showing. It isn't the app's code and shouldn't protect anything |
| `src/plates.js` | Which plate is which byte |
| `src/layers.js` | Where the plates go in each scene, the camera and the light |
| `src/shaders.js`, `src/world.js`, `src/gl.js` | Drawing, straight on WebGL2, without a 3D library |
| `src/main.js` | Scrolling, the controls, sound |
| `test/still.mjs` | Draws one moment of a scene into a file, without a browser |

What the page says has to match the readme and [CLAIMS.md](../docs/CLAIMS.md). Links into the source point at one commit,
so their line numbers stay right. When a number or a limit changes, change it here too.

The font is Schibsted Grotesk, under the SIL Open Font License (`src/grotesk-OFL.txt`).
