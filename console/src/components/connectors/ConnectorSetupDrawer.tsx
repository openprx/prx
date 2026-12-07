import { ExternalLink, Plug, ShieldCheck, Trash2 } from "lucide";
import { For, Show } from "solid-js";
import { type MessageKey, t } from "../../i18n";
import { describeError } from "../../i18n/errors";
import type { ConnectorCategory, ConnectorFieldSpec, ConnectorSpecSummary } from "../../lib/api";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Drawer } from "../ui/drawer";
import { Icon } from "../ui/icon";
import { Input } from "../ui/input";

export function connectorCategoryLabel(category: ConnectorCategory): string {
  return t(`connectors.category.${category}` as MessageKey);
}

export function connectorStatusBadge(connector: ConnectorSpecSummary): {
  tone: "success" | "warning" | "neutral";
  labelKey: MessageKey;
} {
  if (connector.connected) return { tone: "success", labelKey: "connectors.statusConnected" };
  if (connector.configured) return { tone: "warning", labelKey: "connectors.statusConfigured" };
  return { tone: "neutral", labelKey: "connectors.statusNotConnected" };
}

function safeDocsHref(raw?: string | null): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  return /^https?:\/\//i.test(trimmed) ? trimmed : null;
}

export type CustomTransportFormState = {
  transport: "stdio" | "http";
  command: string;
  args: string;
  url: string;
  onTransport: (value: "stdio" | "http") => void;
  onCommand: (value: string) => void;
  onArgs: (value: string) => void;
  onUrl: (value: string) => void;
};

function CustomTransportFields(props: { prefix: string; state: CustomTransportFormState }) {
  const transportId = () => `${props.prefix}-transport`;
  const commandId = () => `${props.prefix}-command`;
  const argsId = () => `${props.prefix}-args`;
  const urlId = () => `${props.prefix}-url`;

  return (
    <div class="flex flex-col gap-3">
      <div class="flex flex-col gap-1">
        <label for={transportId()} class="text-[0.84rem] font-medium text-primary">
          {t("connectors.customTransportLabel")}
        </label>
        <select
          id={transportId()}
          class="prx-input w-full"
          value={props.state.transport}
          onChange={(e) =>
            props.state.onTransport(e.currentTarget.value === "http" ? "http" : "stdio")
          }
        >
          <option value="stdio">{t("connectors.customTransportStdio")}</option>
          <option value="http">{t("connectors.customTransportHttp")}</option>
        </select>
      </div>

      <Show
        when={props.state.transport === "http"}
        fallback={
          <>
            <div class="flex flex-col gap-1">
              <label for={commandId()} class="text-[0.84rem] font-medium text-primary">
                {t("connectors.customCommandLabel")}
              </label>
              <Input
                id={commandId()}
                required
                placeholder={t("connectors.customCommandPlaceholder")}
                value={props.state.command}
                onInput={(e) => props.state.onCommand(e.currentTarget.value)}
                class="w-full font-mono"
              />
            </div>
            <div class="flex flex-col gap-1">
              <label for={argsId()} class="text-[0.84rem] font-medium text-primary">
                {t("connectors.customArgsLabel")}
              </label>
              <textarea
                id={argsId()}
                rows={3}
                value={props.state.args}
                onInput={(e) => props.state.onArgs(e.currentTarget.value)}
                class="prx-input w-full font-mono text-[0.82rem]"
              />
              <span class="text-[0.72rem] text-secondary">{t("connectors.customArgsHint")}</span>
            </div>
          </>
        }
      >
        <div class="flex flex-col gap-1">
          <label for={urlId()} class="text-[0.84rem] font-medium text-primary">
            {t("connectors.customUrlLabel")}
          </label>
          <Input
            id={urlId()}
            required
            type="url"
            placeholder={t("connectors.customUrlPlaceholder")}
            value={props.state.url}
            onInput={(e) => props.state.onUrl(e.currentTarget.value)}
            class="w-full font-mono"
          />
        </div>
      </Show>
    </div>
  );
}

export function ConnectorSetupDrawer(props: {
  connector: ConnectorSpecSummary;
  fieldValues: Record<string, string>;
  secretValues: Record<string, string>;
  customState: CustomTransportFormState;
  saving: boolean;
  error: unknown;
  onFieldChange: (key: string, value: string) => void;
  onSecretChange: (key: string, value: string) => void;
  onSave: () => void;
  onDisconnect: () => void;
  onClose: () => void;
}) {
  const statusMeta = () => connectorStatusBadge(props.connector);
  const docsHref = () => safeDocsHref(props.connector.docs_url);

  const renderField = (field: ConnectorFieldSpec) => {
    const isSecret = field.secret || field.kind === "password";
    const alreadySaved = isSecret && Boolean(props.connector.secrets_set?.[field.key]);
    const isRequired = field.required && !alreadySaved;
    const inputId = `connector-field-${field.key}`;

    return (
      <div class="flex flex-col gap-1.5">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <label for={inputId} class="text-[0.84rem] font-medium text-primary">
            {field.label}
            <Show when={isRequired}>
              <span class="ms-1 text-danger" aria-hidden="true">
                *
              </span>
            </Show>
          </label>
          <Show
            when={alreadySaved}
            fallback={
              <Show when={!isRequired}>
                <span class="text-[0.72rem] text-secondary">{t("connectors.optional")}</span>
              </Show>
            }
          >
            <Badge tone="success">
              <Icon icon={ShieldCheck} size={12} />
              <span>{t("connectors.secretSaved")}</span>
            </Badge>
          </Show>
        </div>

        <Show when={isSecret}>
          <input
            id={inputId}
            type="password"
            autocomplete="new-password"
            required={isRequired}
            placeholder={alreadySaved ? t("connectors.secretKeepHint") : (field.placeholder ?? "")}
            value={props.secretValues[field.key] ?? ""}
            onInput={(e) => props.onSecretChange(field.key, e.currentTarget.value)}
            class="prx-input w-full"
          />
        </Show>

        <Show when={!isSecret && field.kind === "select"}>
          <select
            id={inputId}
            required={isRequired}
            value={props.fieldValues[field.key] ?? ""}
            onChange={(e) => props.onFieldChange(field.key, e.currentTarget.value)}
            class="prx-input w-full"
          >
            <For each={field.options ?? []}>{(opt) => <option value={opt}>{opt}</option>}</For>
          </select>
        </Show>

        <Show when={!isSecret && field.kind !== "select"}>
          <Input
            id={inputId}
            type={field.kind === "url" ? "url" : "text"}
            required={isRequired}
            placeholder={field.placeholder ?? ""}
            value={props.fieldValues[field.key] ?? ""}
            onInput={(e) => props.onFieldChange(field.key, e.currentTarget.value)}
            class="w-full"
          />
        </Show>
      </div>
    );
  };

  return (
    <Drawer side="end" title={props.connector.name} onClose={props.onClose}>
      <div class="flex flex-col gap-4">
        <div class="flex flex-wrap items-center gap-2">
          <Badge tone={statusMeta().tone}>{t(statusMeta().labelKey)}</Badge>
          <Badge>{connectorCategoryLabel(props.connector.category)}</Badge>
          <Show when={props.connector.oauth_supported}>
            <Badge tone="success">{t("connectors.oauthBadge")}</Badge>
          </Show>
          <span class="rounded-full bg-subtle px-2 py-0.5 font-mono text-[0.7rem] uppercase text-secondary">
            {props.connector.transport}
          </span>
        </div>

        <p class="text-[0.85rem] leading-relaxed text-secondary">{props.connector.description}</p>

        <Show when={docsHref()}>
          {(href) => (
            <a
              href={href()}
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex w-fit items-center gap-1.5 text-[0.82rem] font-medium text-accent hover:underline"
            >
              <Icon icon={ExternalLink} size={13} />
              <span>{t("connectors.docsLink")}</span>
            </a>
          )}
        </Show>

        <Show when={props.connector.setup_steps.length > 0}>
          <div class="rounded-xl border border-line bg-subtle/50 p-3.5">
            <h3 class="mb-2 text-[0.78rem] font-semibold uppercase tracking-[0.04em] text-secondary">
              {t("connectors.setupStepsTitle")}
            </h3>
            <ol class="flex flex-col gap-1.5 text-[0.82rem] text-primary">
              <For each={props.connector.setup_steps}>
                {(step, idx) => (
                  <li class="flex items-start gap-2">
                    <span class="mt-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full bg-selected text-[0.68rem] font-semibold text-accent prx-tabular">
                      {idx() + 1}
                    </span>
                    <span class="leading-snug">{step}</span>
                  </li>
                )}
              </For>
            </ol>
          </div>
        </Show>

        <Show when={props.error}>
          <p role="alert" class="rounded-xl bg-danger/10 px-3.5 py-2.5 text-sm text-danger">
            {describeError(props.error)}
          </p>
        </Show>

        <form
          class="flex flex-col gap-4"
          onSubmit={(e) => {
            e.preventDefault();
            props.onSave();
          }}
        >
          <fieldset disabled={props.saving} class="flex flex-col gap-3.5">
            <For each={props.connector.fields}>{(field) => renderField(field)}</For>

            <Show when={props.connector.is_custom}>
              <div class="border-t border-line/70 pt-3">
                <CustomTransportFields prefix="edit-custom" state={props.customState} />
              </div>
            </Show>
          </fieldset>

          <div class="flex flex-wrap items-center justify-between gap-2 border-t border-line pt-4">
            <Show
              when={props.connector.configured || props.connector.is_custom}
              fallback={<span />}
            >
              <Button variant="danger" disabled={props.saving} onClick={props.onDisconnect}>
                <Icon icon={Trash2} size={14} />
                <span>{t("connectors.disconnect")}</span>
              </Button>
            </Show>

            <Button type="submit" disabled={props.saving}>
              <Icon icon={Plug} size={14} />
              <span>{props.saving ? t("connectors.saving") : t("connectors.saveConnect")}</span>
            </Button>
          </div>
        </form>
      </div>
    </Drawer>
  );
}

export function CustomConnectorDrawer(props: {
  customId: string;
  validId: boolean;
  customState: CustomTransportFormState;
  saving: boolean;
  error: unknown;
  onCustomId: (value: string) => void;
  onSave: () => void;
  onClose: () => void;
}) {
  return (
    <Drawer side="end" title={t("connectors.customDrawerTitle")} onClose={props.onClose}>
      <div class="flex flex-col gap-4">
        <p class="text-[0.85rem] leading-relaxed text-secondary">{t("connectors.customDesc")}</p>

        <Show when={props.error}>
          <p role="alert" class="rounded-xl bg-danger/10 px-3.5 py-2.5 text-sm text-danger">
            {describeError(props.error)}
          </p>
        </Show>

        <form
          class="flex flex-col gap-4"
          onSubmit={(e) => {
            e.preventDefault();
            props.onSave();
          }}
        >
          <fieldset disabled={props.saving} class="flex flex-col gap-3.5">
            <div class="flex flex-col gap-1">
              <label for="new-custom-id" class="text-[0.84rem] font-medium text-primary">
                {t("connectors.customIdLabel")}
              </label>
              <Input
                id="new-custom-id"
                required
                placeholder={t("connectors.customIdPlaceholder")}
                value={props.customId}
                onInput={(e) => props.onCustomId(e.currentTarget.value)}
                class="w-full font-mono"
              />
              <span class="text-[0.72rem] text-secondary">{t("connectors.customIdHint")}</span>
            </div>

            <CustomTransportFields prefix="new-custom" state={props.customState} />
          </fieldset>

          <div class="flex items-center justify-end gap-2 border-t border-line pt-4">
            <Button variant="ghost" disabled={props.saving} onClick={props.onClose}>
              {t("common.close")}
            </Button>
            <Button type="submit" disabled={props.saving || !props.validId}>
              <Icon icon={Plug} size={14} />
              <span>{props.saving ? t("connectors.saving") : t("connectors.saveConnect")}</span>
            </Button>
          </div>
        </form>
      </div>
    </Drawer>
  );
}
