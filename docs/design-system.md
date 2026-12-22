# Konae design system

The editor and the apps it makes share one set of tokens and components. This page lists them for people who style an app's pages or change the editor.

To style an app, read [Variants](#variants), [Foundations](#foundations), [In published apps](#in-published-apps) and [Gallery](#gallery). [For people who change Konae](#for-people-who-change-konae) covers the editor's components and the files behind them.

## Variants

Choose **Refugio** or **Neutral** for a new app. Both follow the device's light or dark setting.

| | Refugio | Neutral |
| --- | --- | --- |
| Colors | Cream and rust by day, navy and apricot at night | Grays with black or white actions |
| Type on Konae | DM Sans and Bricolage Grotesque | Geist |
| Corners | 7, 10 and 16px | 4, 6 and 10px |
| Where Konae uses it | Home, docs, invitations, sign-in, MCP consent and the owner workspace, including SQLite | Gallery option and default for new apps |

A project gets a pixel icon from its title. Select the icon in New project or Projects to choose a different motif or return to **Match the title**. This preference stays in the current browser and belongs to the signed-in owner.

## Foundations

Every color, font, corner, shadow and space is a `--ds-*` token.

| Role | Token |
| --- | --- |
| Page background | `--ds-canvas` |
| Cards and dialogs | `--ds-surface` |
| Secondary surfaces | `--ds-subtle` |
| Borders and separators | `--ds-border` |
| Primary and secondary text | `--ds-text`, `--ds-muted` |
| Primary action | `--ds-accent`, `--ds-accent-hover` |
| Selection | `--ds-accent-soft` |
| Status | `--ds-success`, `--ds-warning`, `--ds-danger` |
| Status backgrounds | `--ds-success-soft`, `--ds-warning-soft`, `--ds-danger-soft` |
| Type | `--ds-font`, `--ds-mono` |
| Corners | `--ds-radius-sm`, `--ds-radius`, `--ds-radius-lg` |
| Shadows | `--ds-shadow-sm`, `--ds-shadow`, `--ds-shadow-lg`, `--ds-shadow-dialog` |
| Spacing | `--ds-space-1`, `--ds-space-2`, `--ds-space-3`, `--ds-space-4`, `--ds-space-6`, `--ds-space-8` |

- Body text is 14px. Controls and secondary text use 11 to 13px.
- Both variants use JetBrains Mono for code in Konae.
- The spacing scale is 4, 8, 12, 16, 24 and 32px.

Use the accent for primary actions and selection, and `--ds-blue` for the focus outline. Status colors describe an actual state. Keep decorative color off toolbars and table controls.

## In published apps

In **New project**, choose an app design alongside the template or description. Preview the same controls under **App design** in the [gallery](#gallery).

| Design | Use it for | Default accent |
| --- | --- | --- |
| Neutral (default) | Everyday forms and lists with comfortable spacing | Black in light mode, off-white in dark mode |
| Refugio | Personal tools, clubs and shared lists | Rust in light mode, apricot in dark mode |
| Linear | Compact tables, queues and workspaces | Indigo `#5e56cf` |
| Pasaje | Bold titles, square controls and offset shadows | Orange `#ff5326` |

Open **More styles** for Linear and Pasaje. Choose a custom accent or reset it to the design default. Konae chooses black or white text for contrast. New apps use system fonts and keep their rules in `app/styles.css`. Existing projects keep their own CSS. The editor’s appearance is independent of the app.

Run `konae init --dir bookings --template form --design-system refugio --accent '#146c60'` to start from a folder. Agents can read `platform_guide` topic `design` through MCP or `/reference/design.json` in the editor. Reuse the app's classes and pair `--ds-accent` with `--ds-on-accent`.

A published app gets the design system as one stylesheet, with the components as `.ui-*` classes, such as `.ui-actions` for `Actions` and `.ui-list.ui-steps` for `Steps`.

A page that stands on its own, such as the installation's home in `examples/site`, also uses these classes:

- `.ui-skip` for its skip link.
- `.ui-bar` for a top bar with the name and a few links.
- `.ui-page-wide` on the bar and the page when it needs room beside its text.
- `.ui-pre`, a `figure` with an optional `figcaption` and a `pre`, for code or a message the reader should see whole.

## Gallery

Open `/design-system` in the editor to see the tokens, type, the components with their variants, loading and disabled states, validation and an interactive dialog, in either variant. Open it from the workspace navigation.

The gallery creates no project, uploads no file and deletes no data. Its dialog and success-state demo change only local component state.

## For people who change Konae

Edit `src/ui/neutral.css` for the base tokens, `src/ui/refugio.css` for the warm palette and type, and `src/ui/brand.css` for local fonts and landscapes. Shared controls live in `src/design-system.css` and `src/components/ui/`. Keep page layout in the page stylesheet.

Run `bun run ui:render` to update the app styles, site assets, invitation and server-rendered access pages. Run `bun run templates:render` and `bun run sdk:render` to refresh the templates and agent reference. Use `bun run home:site` and `bun run docs:site` to rebuild the Spanish home and docs.

### Components

Import shared controls from `src/components/ui`. A form or a dialog needs these:

| Component | Options and behavior |
| --- | --- |
| `Button` | `variant` of `primary`, `secondary` (the default), `ghost` or `danger`; `size` of `sm`, `md` or `icon`; `loading` disables the control and sets `aria-busy`. Defaults to `type="button"`. |
| `IconButton` | Requires a `label` for its accessible name and tooltip. |
| `Input`, `Select`, `Textarea` | Native props, including `ref`, `disabled` and `aria-invalid`. |
| `Field` | Connects its label and optional help text to one child control. Keeps an explicit control ID and existing descriptions. |
| `Badge` | `tone` of `neutral`, `accent`, `success`, `warning` or `danger`. |
| `Card` | Shared border, background and corners. Takes normal div props. |
| `EmptyState` | Icon, title, description and optional action. |
| `Skeleton` | A quiet placeholder shape. Give it the width and height of the content that replaces it. Hidden from assistive technology. |
| `LoadingBlock` | One loading surface with `role="status"`, one label for screen readers and skeleton shapes that hold the layout. Use `rows` or your own children. Fades in after 250 ms. `sinceNavigation` counts that from the page load, for boot stages. |
| `Dialog` | Title, optional description and footer, `open`, `onClose`, optional `initialFocus`. Traps focus, handles Escape and restores focus when closed. |

The same module exports more, and the gallery shows them all:

- Controls: `Tabs`, `Switch`, `Checkbox`, `Radio`, `Segmented`, `Alert`, `ToastRegion`, `Progress`, `Avatar`, `Kbd`, `Breadcrumb`, `Disclosure`, `StatStrip`, `Table`, `Tooltip` and `Menu`.
- Charts in `charts.tsx`: `BarChart`, `BarList`, `LineChart`, `DonutChart`, `Sparkline` and `ChartLegend`.
- The page patterns an app uses: `Page`, `PageHeader`, `Lede`, `Actions`, `Steps`, `Identity`, `SectionHead`, `List`, `ListItem`, `Composer`, `Tiles`, `Tile` and `Tick`.

```tsx
import { Button, Dialog, Field, Input } from "./components/ui";

<Dialog
  open={open}
  title="Export app"
  onClose={close}
  footer={<Button variant="primary" onClick={save}>Save changes</Button>}
>
  <div className="ui-dialog-body">
    <Field label="Name" help="Use a name you can recognize later.">
      <Input value={name} onChange={(event) => setName(event.target.value)} />
    </Field>
  </div>
</Dialog>
```

- Use links for navigation and buttons for actions.
- Set `type="submit"` explicitly for form submission.
- Icon-only actions need `IconButton` or an accessible name.
- Give error fields `aria-invalid="true"` and explain the error in the field help.

### Where the editor uses it

The project list, the deploy dialog, the build agent's message box and the Data panel use the shared buttons, inputs, selects, badges, cards, dialogs, empty states and loading blocks.

Settings > Access > Users and Settings > Connections use cards, fields, selects, badges, buttons and confirmation dialogs from the same set. Their layout rules live in `src/components/app-access.css` and use only `--ds-*` tokens, so the system theme carries light and dark.

The other panels keep their own layout selectors with token-based rules in `src/design-system.css`. New controls use the shared components.

### Loading

A screen renders its navigation, header and title on the first paint and keeps them. Whatever is still loading sits inside that frame as skeleton shapes the size of the content that replaces them.

- Use `LoadingBlock` for a surface and `Skeleton` for a single shape.
- Never swap one sentence for another.
- Never show a loader for work that ends in under 250 ms.
- `useLoadingHold` in `src/components/loading-hold.ts` keeps a skeleton that did show on screen for at least 400 ms.
- `heldLazy` in `src/components/held-lazy.tsx` applies the same delay and hold when a panel's module loads. It counts the hold from the fallback's CSS animation, so a late first paint cannot shorten it.
- `BootShell` draws the page and editor chrome while the session check, the code chunk and the project load run.

### Write the published stylesheets

`bun run ui:render` writes the stylesheets published apps get, from `src/ui`, `src/design-system.css` and `src/components/ui`:

- `src/lib/templates/app-ui.generated.ts`, with the shared components and Refugio overrides.
- `examples/site/styles.css` and `examples/invitation/styles.css` use Refugio.
- `kernel-rs/kernel/src/own-page/theme.generated.css` supplies both sign-in pages and authorization forms.

It also bundles the SQL demo as `examples/site/public/sql-demo.generated.mjs`. Run `bun run templates:render` after changing the template CSS or design catalog in `src/lib/templates/design.ts`. `src/lib/templates/app-ui.test.ts` fails when a written file drifts from its source, so run it after changing a token or a component's CSS.

## Read next

- [The Capsule](./capsule.md), the files of an app, its styles among them
- [Example apps](./examples.md)
- [Konae architecture](./architecture.md)
