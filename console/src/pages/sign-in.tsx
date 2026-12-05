import { useNavigate } from "@solidjs/router";
import { createSignal, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get, setToken } from "../lib/api";
import { Language } from "./preferences";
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
    <main class="grid min-h-screen place-items-center p-4">
      <div class="w-full max-w-md">
        <Card>
          <div class="flex items-center justify-between gap-2">
            <h1 class="text-size-page font-semibold">{t("signIn")}</h1>
            <Language />
          </div>
          <p class="text-secondary">{t("login.hint")}</p>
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
                navigate("/overview", { replace: true });
              } catch (err) {
                setToken("");
                setError(err);
              } finally {
                setBusy(false);
              }
            }}
          >
            <label class="flex flex-col gap-2">
              {t("login.token")}
              <input
                ref={input}
                type="password"
                autocomplete="off"
                required
                class="rounded-input border border-input-border bg-input p-3"
              />
            </label>
            <Show when={error()}>
              <p role="alert" class="text-danger">
                {describeError(error())}
              </p>
            </Show>
            <Button type="submit" disabled={busy()}>
              {t("signIn")}
            </Button>
          </form>
        </Card>
      </div>
    </main>
  );
}
