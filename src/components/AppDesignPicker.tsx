import "./app-design-picker.css";
import { accentForeground, designs, type DesignChoice, type DesignId } from "../lib/templates/design";

export function AppDesignPicker({ value, onChange }: { value: DesignChoice; onChange: (choice: DesignChoice) => void }) {
  const { designSystem = "neutral", accent } = value;
  const color = accent ?? designs[designSystem].accent;
  const option = (id: DesignId) => {
    const design = designs[id];
    const fill = accent ?? design.accent;
    return (
      <label key={id} data-design={id}>
        <span className="app-design-sample" data-flavor={id} aria-hidden="true">
          <strong>Aa</strong>
          <span style={accent || id === "linear" || id === "pasaje" ? { backgroundColor: fill, color: accentForeground(fill) } : undefined}>+</span>
        </span>
        <input type="radio" name="app-design" value={id} checked={id === designSystem}
          onChange={() => onChange({ ...value, designSystem: id })} />
        {design.name}
      </label>
    );
  };
  return (
    <fieldset className="app-design">
      <legend>App design</legend>
      <div className="app-design-options">
        {option("neutral")}{option("refugio")}
      </div>
      <details className="more-designs">
        <summary>More styles</summary>
        <div className="app-design-options">{option("linear")}{option("pasaje")}</div>
      </details>
      <p>{designs[designSystem].description} To change it later, describe the look you want or edit the app's styles in Files.</p>
      <div className="app-design-accent">
        <label>Accent <input type="color" value={color} onChange={(event) => onChange({ ...value, accent: event.target.value })} /></label>
        <code>{color}</code>
        {accent && <button type="button" onClick={() => onChange({ designSystem })}>Reset accent</button>}
      </div>
    </fieldset>
  );
}
