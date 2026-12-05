import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { del, get, patch, post } from "../lib/api";

type Skill = { name: string; description: string; location: string; enabled: boolean };
type Discovery = {
  name: string;
  url: string;
  description: string;
  has_license: boolean;
  owner: string;
};
type Proposal = {
  proposal_id: string;
  skill_id: string;
  status: string;
  status_reason?: string;
  baseline_revision?: string;
  expected_generation: number;
  blocked_by?: string;
};
const l = (key: string) => t(`automation.${key}` as MessageKey);
export function Skills() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const signal = controller.signal;
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<unknown>();
  const run = async (fn: () => Promise<unknown>) => {
    if (busy()) return;
    setBusy(true);
    setError(undefined);
    try {
      await fn();
    } catch (cause) {
      if (!signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  const [skills, setSkills] = createSignal<Skill[]>([]);
  const [results, setResults] = createSignal<Discovery[]>([]);
  const [proposals, setProposals] = createSignal<Proposal[]>([]);
  const [status, setStatus] = createSignal<unknown>();
  const [tab, setTab] = createSignal<"installed" | "discover" | "lifecycle">("installed");
  const load = async () => {
    setSkills((await get<{ skills: Skill[] }>("/api/skills", signal)).skills);
  };
  const lifecycle = async () => {
    const [s, p] = await Promise.all([
      get("/api/skills/lifecycle/status", signal),
      get<{ proposals: Proposal[] }>("/api/skills/lifecycle/proposals", signal),
    ]);
    setStatus(s);
    setProposals(p.proposals);
  };
  const install = (name: string, url: string) => {
    if (window.confirm(l("confirmInstall")))
      void run(async () => {
        await post("/api/skills/install", { name, url }, signal);
        await load();
      });
  };
  void run(load);
  return (
    <div class="flex flex-col gap-4">
      <div class="flex flex-wrap gap-2">
        <Button variant="secondary" disabled={busy()} onClick={() => void run(load)}>
          {l("refresh")}
        </Button>
      </div>
      <Show when={busy()}>
        <LoadingState />
      </Show>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {describeError(error())}
        </p>
      </Show>
      <nav class="flex gap-2">
        <For each={["installed", "discover", "lifecycle"] as const}>
          {(k) => (
            <Button
              variant={tab() === k ? "primary" : "secondary"}
              disabled={busy()}
              onClick={() => {
                setTab(k);
                if (k === "lifecycle") void run(lifecycle);
              }}
            >
              {l(k)}
            </Button>
          )}
        </For>
      </nav>
      <Show when={tab() === "installed"}>
        <p>{l("diagnosticsUnavailable")}</p>
        <For each={skills()} fallback={<EmptyState />}>
          {(s) => (
            <Card class="grid gap-2">
              <h2>
                <bdi>{s.name}</bdi> · {l(s.enabled ? "active" : "paused")}
              </h2>
              <p dir="auto">{s.description}</p>
              <p class="break-all">
                <bdi>{s.location}</bdi>
              </p>
              <div class="flex gap-2">
                <Button
                  disabled={busy()}
                  onClick={() =>
                    void run(async () => {
                      await patch(`/api/skills/${encodeURIComponent(s.name)}/toggle`, {}, signal);
                      await load();
                    })
                  }
                >
                  {l(s.enabled ? "disable" : "enable")}
                </Button>
                <Button
                  variant="danger"
                  disabled={busy()}
                  onClick={() => {
                    if (window.confirm(l("confirmRemove")))
                      void run(async () => {
                        await del(`/api/skills/${encodeURIComponent(s.name)}`, signal);
                        await load();
                      });
                  }}
                >
                  {l("remove")}
                </Button>
              </div>
            </Card>
          )}
        </For>
      </Show>
      <Show when={tab() === "discover"}>
        <Card>
          <form
            class="grid gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              const query = String(new FormData(e.currentTarget).get("query"));
              void run(async () =>
                setResults(
                  (
                    await get<{ results: Discovery[] }>(
                      `/api/skills/discover?query=${encodeURIComponent(query)}`,
                      signal,
                    )
                  ).results,
                ),
              );
            }}
          >
            <label>
              {l("search")}
              <input name="query" class="prx-input w-full" />
            </label>
            <Button type="submit" disabled={busy()}>
              {l("search")}
            </Button>
          </form>
        </Card>
        <For each={results()} fallback={<EmptyState />}>
          {(r) => (
            <Card class="grid gap-2">
              <h2>
                <bdi>
                  {r.owner}/{r.name}
                </bdi>
              </h2>
              <p dir="auto">{r.description}</p>
              <p class="break-all">
                <bdi>{r.url}</bdi>
              </p>
              <p>
                {l("license")}: {r.has_license ? l("yes") : l("no")}
              </p>
              <Button disabled={busy()} onClick={() => install(r.name, r.url)}>
                {l("install")}
              </Button>
            </Card>
          )}
        </For>
      </Show>
      <Show when={tab() === "lifecycle"}>
        <Card>
          <Button disabled={busy()} onClick={() => void run(lifecycle)}>
            {l("refresh")}
          </Button>
          <pre dir="ltr" class="whitespace-pre-wrap break-all">
            {JSON.stringify(status(), null, 2)}
          </pre>
        </Card>
        <For each={proposals()} fallback={<EmptyState />}>
          {(p) => (
            <Card class="grid gap-2">
              <h2>
                <bdi>{p.skill_id}</bdi> · <bdi>{p.status}</bdi>
              </h2>
              <p class="break-all">
                <bdi>{p.proposal_id}</bdi>
              </p>
              <p dir="auto">{p.status_reason || p.blocked_by}</p>
              <Button
                disabled={busy()}
                onClick={() => {
                  if (window.confirm(l("confirmCancel")))
                    void run(async () => {
                      await post(
                        `/api/skills/lifecycle/proposals/${encodeURIComponent(p.proposal_id)}/cancel`,
                        {},
                        signal,
                      );
                      await lifecycle();
                    });
                }}
              >
                {l("cancel")}
              </Button>
            </Card>
          )}
        </For>
        <Card>
          <form
            class="grid gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              const d = new FormData(e.currentTarget);
              const skill_id = String(d.get("skill"));
              const revision_id = String(d.get("revision"));
              const expected_generation = Number(d.get("generation"));
              if (window.confirm(l("confirmRollback")))
                void run(async () => {
                  await post(
                    "/api/skills/lifecycle/rollback",
                    { skill_id, revision_id, expected_generation },
                    signal,
                  );
                  await lifecycle();
                });
            }}
          >
            <label>
              {l("skillId")}
              <input name="skill" required class="prx-input w-full" />
            </label>
            <label>
              {l("revision")}
              <input name="revision" required class="prx-input w-full" />
            </label>
            <label>
              {l("generation")}
              <input name="generation" type="number" min="0" required class="prx-input w-full" />
            </label>
            <Button type="submit" disabled={busy()}>
              {l("rollback")}
            </Button>
          </form>
        </Card>
      </Show>
    </div>
  );
}
