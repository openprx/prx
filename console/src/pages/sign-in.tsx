import { useNavigate } from "@solidjs/router";
import { Sparkles } from "lucide";
import { createSignal, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Icon } from "../components/ui/icon";
import { t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get, setToken } from "../lib/api";
import { Language, Theme } from "./preferences";

export function SignIn() {
  const navigate = useNavigate();
  const [error, setError] = createSignal<unknown>();
  const [busy, setBusy] = createSignal(false);
  let input: HTMLInputElement | undefined;
  const controller = new AbortController();
  onCleanup(() => {
    controller.abort();
    if (input) input.value = "";
  });

  return (
    <main class="relative flex min-h-dvh flex-col items-center justify-center bg-bg px-4 py-10">
      <div class="absolute top-4 end-4 flex items-center gap-1.5">
        <Theme />
        <Language />
      </div>

      <div class="w-full max-w-[25rem]">
        <div class="mb-7 flex flex-col items-center gap-3 text-center">
          <div class="flex h-12 w-12 items-center justify-center rounded-2xl bg-accent text-accent-ink shadow-[var(--prx-shadow-sm)]">
            <Icon icon={Sparkles} size={22} />
          </div>
          <h1 class="prx-editorial-heading text-[1.9rem] leading-tight text-primary">
            {t("signIn")}
          </h1>
          <p class="max-w-xs text-[0.875rem] leading-relaxed text-secondary">{t("login.hint")}</p>
        </div>

        <div class="rounded-2xl border border-line bg-card p-6 shadow-[var(--prx-shadow-md)]">
          <form
            class="flex flex-col gap-4"
            onSubmit={async (e) => {
              e.preventDefault();
              if (!input) return;
              setToken(input.value);
              input.value = "";
              setBusy(true);
              setError(undefined);
              try {
                await get("/api/status", controller.signal);
                navigate("/chat", { replace: true });
              } catch (err) {
                setToken("");
                setError(err);
              } finally {
                setBusy(false);
              }
            }}
          >
            <label class="flex flex-col gap-1.5">
              <span class="text-[0.8125rem] font-medium text-secondary">{t("login.token")}</span>
              <input
                ref={input}
                type="password"
                autocomplete="off"
                required
                class="prx-input py-2.5"
              />
            </label>
            <Show when={error()}>
              <p role="alert" class="rounded-xl bg-danger/10 px-3.5 py-2.5 text-sm text-danger">
                {describeError(error())}
              </p>
            </Show>
            <Button type="submit" disabled={busy()} class="mt-1 h-10 w-full">
              {t("signIn")}
            </Button>
          </form>
        </div>
      </div>
    </main>
  );
}
