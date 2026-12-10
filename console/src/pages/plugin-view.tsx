import { RefreshCw } from "lucide";
import { createSignal, For, Show } from "solid-js";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { Icon } from "../components/ui/icon";
import { EmptyState } from "../components/ui/state";
import { diyUiPlugins } from "../diy/store";
import { t } from "../i18n";
import { SandboxPluginFrame } from "../sdk/SandboxPluginFrame";

export function PluginView(props: { pluginId: string }) {
  const [nonce, setNonce] = createSignal(0);
  const plugin = () => diyUiPlugins().find((item) => item.id === props.pluginId);

  return (
    <Show
      when={plugin()}
      fallback={
        <Card>
          <EmptyState text={t("plugin.notFound")} />
          <a href="/market" class="text-accent hover:underline">
            {t("nav.market")}
          </a>
        </Card>
      }
    >
      {(p) => (
        <div class="flex flex-col gap-4">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex flex-wrap items-center gap-2">
              <h1 class="text-size-page font-semibold">{p().name}</h1>
              <Badge>
                <bdi>v{p().version}</bdi>
              </Badge>
              <Badge tone={p().enabled ? "success" : "warning"}>
                {t(p().enabled ? "diy.enabled" : "diy.disabled")}
              </Badge>
              <Badge>
                <bdi>{p().tier}</bdi>
              </Badge>
            </div>
            <Button variant="secondary" onClick={() => setNonce((n) => n + 1)}>
              <Icon icon={RefreshCw} />
              {t("plugin.reloadFrame")}
            </Button>
          </div>
          <p class="text-secondary" dir="auto">
            {p().description}
          </p>
          <div class="flex flex-wrap items-center gap-2 text-size-caption">
            <span class="text-secondary">{t("market.permissions")}:</span>
            <For each={p().permissions}>
              {(perm) => (
                <Badge>
                  <bdi>{perm}</bdi>
                </Badge>
              )}
            </For>
          </div>
          <Show
            when={p().enabled}
            fallback={
              <Card>
                <p class="text-secondary">{t("plugin.disabledNotice")}</p>
              </Card>
            }
          >
            <SandboxPluginFrame plugin={p()} variant="full" reloadNonce={nonce()} />
          </Show>
        </div>
      )}
    </Show>
  );
}
