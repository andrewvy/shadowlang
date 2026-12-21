# shadowlang/assets

Images and stylesheets made from an app's assets, by recipe: crops and sizes, responsive `<picture>` and `srcset`, and stylesheet bundles.

Every function an app calls is pure. It builds a recipe, a value that names an output by the hash of its work and its input, and markup takes a recipe wherever it takes a URL, so `<img src={assets.cover(photo, 96, 96)}>` links a 96x96 AVIF that is made once and then served for good. No request ever waits on one.

## Install

The work runs with the `Derive` effect, so allow it when you add the library:

```sh
shadow lib add shadowlang/assets --allow Derive
```

## Images

[assets.cover] crops to fill a box, [assets.contain] fits inside one, and [assets.picture] writes a `<picture>` with a source per format and the size filled in so the page doesn't shift. The sizes are plain arithmetic you can check:

```shadow
assets.coverBox(4000, 3000, 400, 400) == assets.Box { x: 500, y: 0, w: 3000, h: 3000 }
```

To make an upload's sizes when it is saved rather than on first view, enqueue [assets.warm] with the recipes.

## Stylesheets

[assets.bundle] joins several stylesheets into one, in order, and [assets.stylesheet] links it.
