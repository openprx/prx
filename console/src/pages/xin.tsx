import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { del, get, post } from "../lib/api";

type Job = {
  id: string;
  name: string;
  status: string;
  enabled: boolean;
  steps_total?: number;
  steps_completed?: number;
};
type Step = {
  id: string;
  key: string;
  name: string;
  status: string;
  depends_on: string[];
  blocked: boolean;
};
const l = (key: string) => t(`automation.${key}` as MessageKey);
export function Xin() {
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
  const [goals, setGoals] = createSignal<Job[]>([]);
  const [tasks, setTasks] = createSignal<Job[]>([]);
  const [detail, setDetail] = createSignal<{ id: string; steps: Step[] }>();
  const inspect = async (id: string) =>
    setDetail({
      id,
      steps: (
        await get<{ steps: Step[] }>(`/api/xin/goals/${encodeURIComponent(id)}/steps`, signal)
      ).steps,
    });
  const load = async () => {
    const [g, t] = await Promise.all([
      get<{ goals: Job[] }>("/api/xin/goals", signal),
      get<{ tasks: Job[] }>("/api/xin/tasks", signal),
    ]);
    setGoals(g.goals);
    setTasks(t.tasks);
    const id = detail()?.id;
    if (id && g.goals.some((row) => row.id === id)) await inspect(id);
    else setDetail(undefined);
  };
  const control = (
    kind: "goals" | "tasks",
    id: string,
    action: "pause" | "resume" | "cancel" | "run",
  ) =>
    void run(async () => {
      await post(`/api/xin/${kind}/${encodeURIComponent(id)}/${action}`, {}, signal);
      await load();
    });
  const remove = (kind: "goals" | "tasks", id: string) => {
    if (window.confirm(l("confirmRemove")))
      void run(async () => {
        await del(`/api/xin/${kind}/${encodeURIComponent(id)}`, signal);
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
      <Card>
        <h2>{l("create")}</h2>
        <form
          class="grid gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            const f = e.currentTarget;
            const d = new FormData(f);
            const name = String(d.get("name"));
            const kind = d.get("kind");
            const payload = String(d.get("payload"));
            void run(async () => {
              if (kind === "goal")
                await post(
                  "/api/xin/goals",
                  { name, steps: [{ name, payload, execution_mode: "agent_session" }] },
                  signal,
                );
              else
                await post(
                  "/api/xin/tasks",
                  { name, payload, execution_mode: "agent_session" },
                  signal,
                );
              f.reset();
              await load();
            });
          }}
        >
          <label>
            {l("kind")}
            <select name="kind" class="prx-input w-full">
              <option value="task">{l("tasks")}</option>
              <option value="goal">{l("goals")}</option>
            </select>
          </label>
          <label>
            {l("name")}
            <input name="name" required class="prx-input w-full" />
          </label>
          <label>
            {l("prompt")}
            <textarea name="payload" required class="prx-input w-full" />
          </label>
          <Button type="submit" disabled={busy()}>
            {l("create")}
          </Button>
        </form>
      </Card>
      <For each={["goals", "tasks"] as const}>
        {(kind) => (
          <Card class="grid gap-2">
            <h2>{l(kind)}</h2>
            <For each={kind === "goals" ? goals() : tasks()} fallback={<EmptyState />}>
              {(row) => (
                <div class="grid gap-2 border-b pb-2">
                  <h3>
                    <bdi>{row.name}</bdi> · <bdi>{row.status}</bdi>
                  </h3>
                  <Show when={kind === "goals"}>
                    <p>
                      {row.steps_completed}/{row.steps_total}
                    </p>
                  </Show>
                  <div class="flex flex-wrap gap-2">
                    <Button
                      disabled={busy()}
                      onClick={() => control(kind, row.id, row.enabled ? "pause" : "resume")}
                    >
                      {l(row.enabled ? "pause" : "resume")}
                    </Button>
                    <Button disabled={busy()} onClick={() => control(kind, row.id, "run")}>
                      {l("run")}
                    </Button>
                    <Button disabled={busy()} onClick={() => control(kind, row.id, "cancel")}>
                      {l("cancel")}
                    </Button>
                    <Show when={kind === "goals"}>
                      <Button disabled={busy()} onClick={() => void run(() => inspect(row.id))}>
                        {l("steps")}
                      </Button>
                    </Show>
                    <Button variant="danger" disabled={busy()} onClick={() => remove(kind, row.id)}>
                      {l("remove")}
                    </Button>
                  </div>
                </div>
              )}
            </For>
          </Card>
        )}
      </For>
      <Show when={detail()}>
        {(d) => (
          <Card>
            <h2>
              {l("steps")} · <bdi>{d().id}</bdi>
            </h2>
            <For each={d().steps} fallback={<EmptyState />}>
              {(step) => (
                <div class="grid gap-2 border-b pb-2">
                  <h3>
                    <bdi>{step.key}</bdi> · <bdi>{step.name}</bdi> · <bdi>{step.status}</bdi>
                  </h3>
                  <p>
                    {l("dependencies")}: <bdi>{step.depends_on.join(", ") || "—"}</bdi>
                  </p>
                  <Show when={step.blocked}>
                    <p>{l("blocked")}</p>
                  </Show>
                  <div class="flex gap-2">
                    <Button
                      disabled={busy()}
                      onClick={() =>
                        void run(async () => {
                          await post(
                            `/api/xin/steps/${encodeURIComponent(step.id)}/retry`,
                            {},
                            signal,
                          );
                          await load();
                        })
                      }
                    >
                      {l("retry")}
                    </Button>
                    <Button
                      disabled={busy()}
                      onClick={() => {
                        if (window.confirm(l("confirmSkip")))
                          void run(async () => {
                            await post(
                              `/api/xin/steps/${encodeURIComponent(step.id)}/skip`,
                              {},
                              signal,
                            );
                            await load();
                          });
                      }}
                    >
                      {l("skip")}
                    </Button>
                  </div>
                </div>
              )}
            </For>
          </Card>
        )}
      </Show>
    </div>
  );
}
