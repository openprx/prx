import { For } from "solid-js";
import { t } from "../../i18n";
import { Button } from "../ui/button";
export function Composer(props: {
  value: string;
  onInput: (value: string) => void;
  onSend: () => void;
  busy: boolean;
  disabled: boolean;
  onStop: () => void;
  canStop: boolean;
  templates: { title: string; content: string }[];
}) {
  return (
    <form
      class="grid gap-2 border-t border-line bg-card p-3"
      onSubmit={(e) => {
        e.preventDefault();
        props.onSend();
      }}
    >
      <textarea
        aria-label={t("chat.message")}
        placeholder={t("chat.message")}
        class="prx-input min-h-24 resize-y"
        value={props.value}
        onInput={(e) => props.onInput(e.currentTarget.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
            e.preventDefault();
            props.onSend();
          }
        }}
      />
      <div class="flex flex-wrap items-center gap-2">
        <Button
          variant="secondary"
          disabled={props.busy || props.disabled}
          onClick={() => props.onInput("/compact")}
        >
          /compact
        </Button>
        <select
          aria-label={t("nav.prompts")}
          class="prx-input max-w-48"
          value=""
          onChange={(e) => {
            const template = props.templates[Number(e.currentTarget.value)];
            if (e.currentTarget.value !== "" && template) props.onInput(template.content);
            e.currentTarget.value = "";
          }}
        >
          <option value="">{t("nav.prompts")}</option>
          <For each={props.templates}>
            {(template, index) => <option value={index()}>{template.title}</option>}
          </For>
        </select>
        <div class="ms-auto flex gap-2">
          <Button variant="danger" disabled={!props.canStop} onClick={props.onStop}>
            {t("chat.stop")}
          </Button>
          <Button type="submit" disabled={props.busy || props.disabled || !props.value.trim()}>
            {t("chat.send")}
          </Button>
        </div>
      </div>
    </form>
  );
}
