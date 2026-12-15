# GUI Widget Screenshot Comparison

This sheet captures the before and after screenshots used to validate the lower-half responsive layout work.

## 1080p Controls

| Before | After |
| --- | --- |
| `1080p controls before: .state/gui-widgets-screenshot-review-20260411-114858/hd/extracted/01-tab0-controls.png` (untracked local capture) | `1080p controls after: .state/gui-widgets-hd-lower-half-20260411-124610/partial/01-tab0-controls.png` (untracked local capture) |

## 480p Controls

| Before | After |
| --- | --- |
| `480p controls before: .state/gui-widgets-screenshot-review-20260411-114858/480p/extracted/01-tab0-controls.png` (untracked local capture) | `480p controls after: .state/gui-widgets-480-lower-half-20260411-124840/partial/01-tab0-controls.png` (untracked local capture) |

## 480p Data

| Before | After |
| --- | --- |
| `480p data before: .state/gui-widgets-screenshot-review-20260411-114858/480p/extracted/03-tab2-data.png` (untracked local capture) | `480p data after: .state/gui-widgets-480-after-full-20260411-132514/extracted/03-tab2-data.png` (untracked local capture) |

Observed change: the filter label is removed on short shells, the table keeps more usable height, and the right-side lower cards lose enough chrome to avoid crowding.

## 480p Layout

| Before | After |
| --- | --- |
| `480p layout before: .state/gui-widgets-screenshot-review-20260411-114858/480p/extracted/04-tab3-layout.png` (untracked local capture) | `480p layout after: .state/gui-widgets-480-after-full-20260411-132514/extracted/04-tab3-layout.png` (untracked local capture) |

Observed change: the canvas subtitle is removed on short shells, the overlay section gets more height, and the lower overlay buttons stay within the card without colliding with surrounding chrome.

## Validation

- Latest quick probe run: `.state/gui-widgets-data-layout-quick-20260411-132432`
- Latest full 480p capture: `.state/gui-widgets-480-after-full-20260411-132514`
- Interaction result across `hd`, `720p`, and `480p`: `passed=12 total=12`
