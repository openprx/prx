import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { del, get, post } from "../lib/api";

type Job = {
  id: string;
  name?: string;
  schedule: string;
  enabled: boolean;
  next_run_at: string;
  terminal_state?: unknown;
};
type History = {
  runs: { id: string; status: string; started_at: string; duration_ms: number; output?: string }[];
};

const l = (key: string) => t(`automation.${key}` as MessageKey);
export function Schedules() {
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
  const [jobs, setJobs] = createSignal<Job[]>([]);
  const [status, setStatus] = createSignal<{
    active: number;
    paused: number;
    terminal: number;
    claimed: number;
  }>();
  const [history, setHistory] = createSignal<{ id: string; data: History }>();
  const load = async () => {
    const [j, s] = await Promise.all([
      get<{ jobs: Job[] }>("/api/cron/jobs", signal),
      get<{ active: number; paused: number; terminal: number; claimed: number }>(
        "/api/cron/status",
        signal,
      ),
    ]);
    setJobs(j.jobs);
    setStatus(s);
  };
  const control = (id: string, action: "pause" | "resume" | "run") =>
    void run(async () => {
      await post(`/api/cron/jobs/${encodeURIComponent(id)}/${action}`, {}, signal);
      await load();
    });
  void run(load);
  return (
    <div class="flex flex-col gap-4">
      <Button variant="secondary" disabled={busy()} onClick={() => void run(load)}>
        {l("refresh")}
      </Button>
      <Show when={busy()}>
        <LoadingState />
      </Show>
      <Show when={error()}>
        <p role="alert" class="text-danger">
          {describeError(error())}
        </p>
      </Show>
      <Show when={status()}>
        {(s) => (
          <Card>
            {l("active")}: {s().active} · {l("paused")}: {s().paused} · {l("terminal")}:{" "}
            {s().terminal} · {l("claimed")}: {s().claimed}
          </Card>
        )}
      </Show>
      <Card>
        <form
          class="grid gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            const f = e.currentTarget;
            const d = new FormData(f);
            const name = String(d.get("name"));
            const expression = String(d.get("expression"));
            const command = String(d.get("command"));
            void run(async () => {
              await post("/api/cron/jobs", { name, expression, command }, signal);
              f.reset();
              await load();
            });
          }}
        >
          <h2>{l("create")}</h2>
          <label>
            {l("name")}
            <input name="name" class="prx-input w-full" required />
          </label>
          <label>
            {l("expression")}
            <input name="expression" class="prx-input w-full" placeholder="0 9 * * *" required />
          </label>
          <label>
            {l("command")}
            <input name="command" class="prx-input w-full" required />
          </label>
          <Button type="submit" disabled={busy()}>
            {l("create")}
          </Button>
        </form>
      </Card>
      <For each={jobs()} fallback={<EmptyState />}>
        {(job) => (
          <Card class="grid gap-2">
            <h2>
              <bdi>{job.name || job.id}</bdi>
            </h2>
            <p>
              <bdi>{job.schedule}</bdi> ·{" "}
              {job.terminal_state ? l("terminal") : job.enabled ? l("active") : l("paused")}
            </p>
            <p>
              {l("nextRun")}: <bdi>{job.next_run_at}</bdi>
            </p>
            <div class="flex flex-wrap gap-2">
              <Button
                disabled={busy() || !!job.terminal_state}
                onClick={() => control(job.id, job.enabled ? "pause" : "resume")}
              >
                {l(job.enabled ? "pause" : "resume")}
              </Button>
              <Button
                disabled={busy() || !!job.terminal_state}
                onClick={() => control(job.id, "run")}
              >
                {l("run")}
              </Button>
              <Button
                disabled={busy()}
                onClick={() =>
                  void run(async () =>
                    setHistory({
                      id: job.id,
                      data: await get<History>(
                        `/api/cron/jobs/${encodeURIComponent(job.id)}/runs`,
                        signal,
                      ),
                    }),
                  )
                }
              >
                {l("history")}
              </Button>
              <Button
                variant="danger"
                disabled={busy()}
                onClick={() => {
                  if (window.confirm(l("confirmRemove")))
                    void run(async () => {
                      await del(`/api/cron/jobs/${encodeURIComponent(job.id)}`, signal);
                      setHistory(undefined);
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
      <Show when={history()}>
        {(h) => (
          <Card>
            <h2>
              {l("history")} · <bdi>{h().id}</bdi>
            </h2>
            <For each={h().data.runs} fallback={<EmptyState />}>
              {(r) => (
                <details>
                  <summary>
                    <bdi>{r.started_at}</bdi> · <bdi>{r.status}</bdi> ·{" "}
                    <bdi>{r.duration_ms} ms</bdi>
                  </summary>
                  <pre dir="ltr" class="whitespace-pre-wrap break-all">
                    {r.output}
                  </pre>
                </details>
              )}
            </For>
          </Card>
        )}
      </Show>
    </div>
  );
}
