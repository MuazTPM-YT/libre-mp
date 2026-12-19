import { Modal } from './Modal';

export type Appearance = 'system' | 'light' | 'dark';
// login dialect: auto = projector capabilities decide; new = 0x0101 login; old = EasyMP-era 0x0004 login
export type ProjectorType = 'auto' | 'new' | 'old';
// fit = keep screen shape, bars where it differs; fill = stretch over the whole picture
export type Picture = 'fit' | 'fill';

export interface AppSettings {
  // follow os, or force light / dark
  appearance: Appearance;
  // rejoin last projector when app opens
  autoReconnect: boolean;
  // small notices for things that happen out of view
  showNotifications: boolean;
  projectorType: ProjectorType;
  picture: Picture;
}

export const defaultSettings: AppSettings = {
  appearance: 'system',
  autoReconnect: false,
  showNotifications: true,
  projectorType: 'auto',
  picture: 'fit',
};

interface Props {
  isOpen: boolean;
  onClose: () => void;
  settings: AppSettings;
  onApply: (settings: AppSettings) => void;
}

const SWITCHES: { key: 'autoReconnect' | 'showNotifications'; label: string; hint: string }[] = [
  { key: 'autoReconnect', label: 'Reconnect on launch', hint: 'Connect to the last projector when LibreMP opens.' },
  { key: 'showNotifications', label: 'Notifications', hint: 'Show a short notice when casting stops.' },
];

const PROJECTOR_TYPES: [ProjectorType, string][] = [
  ['auto', 'Automatic'],
  ['new', 'Newer'],
  ['old', 'Older'],
];

const PICTURES: [Picture, string][] = [
  ['fit', 'Fit'],
  ['fill', 'Fill'],
];

const APPEARANCES: [Appearance, string][] = [
  ['system', 'System'],
  ['light', 'Light'],
  ['dark', 'Dark'],
];

// radio group: one tab stop, arrows move the choice (wai-aria radio pattern)
function Segmented<T extends string>({
  labelledBy,
  options,
  value,
  onChange,
}: {
  labelledBy: string;
  options: [T, string][];
  value: T;
  onChange: (value: T) => void;
}) {
  const onKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
    if (!step) return;
    e.preventDefault();
    const at = options.findIndex(([v]) => v === value);
    const next = (at + step + options.length) % options.length;
    onChange(options[next][0]);
    e.currentTarget.querySelectorAll<HTMLButtonElement>('button')[next]?.focus();
  };
  return (
    <div className="lm-seg" role="radiogroup" aria-labelledby={labelledBy} onKeyDown={onKeyDown}>
      {options.map(([v, label]) => (
        <button
          key={v}
          type="button"
          role="radio"
          aria-checked={value === v}
          tabIndex={value === v ? 0 : -1}
          onClick={() => onChange(v)}
        >
          {label}
        </button>
      ))}
    </div>
  );
}

// settings sheet: appearance, picture, projector type, two switches
export function SettingsModal({ isOpen, onClose, settings, onApply }: Props) {
  return (
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      onSubmit={onClose}
      title="Settings"
      footer={
        <button type="submit" className="lm-btn primary">
          Done
        </button>
      }
    >
      <div className="lm-setting">
        <div>
          <strong id="lm-appearance">Appearance</strong>
        </div>
        <Segmented
          labelledBy="lm-appearance"
          options={APPEARANCES}
          value={settings.appearance}
          onChange={(appearance) => onApply({ ...settings, appearance })}
        />
      </div>
      <div className="lm-setting">
        <div>
          <strong id="lm-picture">Picture</strong>
          <span>Fill stretches to the whole screen.</span>
        </div>
        <Segmented
          labelledBy="lm-picture"
          options={PICTURES}
          value={settings.picture}
          onChange={(picture) => onApply({ ...settings, picture })}
        />
      </div>
      <div className="lm-setting">
        <div>
          <strong id="lm-projector-type">Projector type</strong>
          <span>Keep Automatic unless casting fails.</span>
        </div>
        <Segmented
          labelledBy="lm-projector-type"
          options={PROJECTOR_TYPES}
          value={settings.projectorType}
          onChange={(projectorType) => onApply({ ...settings, projectorType })}
        />
      </div>
      {SWITCHES.map(({ key, label, hint }) => (
        <div className="lm-setting" key={key}>
          <div>
            <strong>{label}</strong>
            <span>{hint}</span>
          </div>
          <button
            type="button"
            className="lm-switch"
            role="switch"
            aria-checked={settings[key]}
            aria-label={label}
            onClick={() => onApply({ ...settings, [key]: !settings[key] })}
          />
        </div>
      ))}
    </Modal>
  );
}
