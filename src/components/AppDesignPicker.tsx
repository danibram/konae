import "./app-design-picker.css";
import { accentForeground, designs, type DesignChoice, type DesignId } from "../lib/templates/design";

export function AppDesignPicker({ value, onChange }: { value: DesignChoice; onChange: (choice: DesignChoice) => void }) {
  const { designSystem = "neutral", accent } = value;
  const color = accent ?? designs[designSystem].accent;
  return (
    <fieldset className="app-design">
      <legend>App design</legend>
      <div className="app-design-options">
        {(Object.keys(designs) as DesignId[]).map((id) => {
          const design = designs[id];
          const fill = accent ?? design.accent;
          return (
            <label key={id} data-design={id}>
              <span className="app-design-sample" aria-hidden="true">
                <strong>Aa</strong>
                <span style={{ backgroundColor: fill, color: accentForeground(fill) }}>+</span>
              </span>
              <input type="radio" name="app-design" value={id} checked={id === designSystem}
                onChange={() => onChange({ ...value, designSystem: id })} />
              {design.name}
            </label>
          );
        })}
      </div>
      <p>{designs[designSystem].description}</p>
      <div className="app-design-accent">
        <label>Accent <input type="color" value={color} onChange={(event) => onChange({ ...value, accent: event.target.value })} /></label>
        <code>{color}</code>
        {accent && <button type="button" onClick={() => onChange({ designSystem })}>Reset accent</button>}
      </div>
    </fieldset>
  );
}
