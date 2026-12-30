# Changes

## 1.2.38
- Batch each persistent resource pack's glyph index into one file read at startup instead of one read per glyph.
- Redraw the full circular conversation frame while scrolling, including content underneath floating overlays.
- Keep the Reply + microphone control painted above moving conversation content.
- Remove the vertical scroll thumb/track.
- Keep numeric preparation progress white and without a percent sign.
- Preserve avatar quality, timestamp message identity and embedded notification line breaks.

## 1.2.37
- Move the core Latin typeface bitmap data into persistent resource pack 6; preserve the exact bitmap bytes and glyph metrics.
- Keep the app in a preparation state until core-font and selected-language packs have been validated.
- Show byte-acknowledged resource progress and recheck selected language packs on keyboard changes.
- Retain direct touch scrolling and partial conversation redraw; prefetch four history messages per page.
- Omit the sender avatar/app icon from the conversation detail header.
- Use a Reply control with a microphone action that opens dictation directly.
- Preserve avatar transfer and storage behavior.

## 1.2.35
- Keep the conversation detail screen free of sender avatars and show the Reply plus microphone control.
- Add embedded-newline and timestamp-based message separation.
- Add direct conversation touch scrolling and partial viewport redraw.
