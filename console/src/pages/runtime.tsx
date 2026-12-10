import { createSignal, For, onCleanup, Show } from "solid-js";
import { Button } from "../components/ui/button";
import { Card } from "../components/ui/card";
import { EmptyState, LoadingState } from "../components/ui/state";
import { type MessageKey, t } from "../i18n";
import { describeError } from "../i18n/errors";
import { get, post } from "../lib/api";

const label = (key: string) => t(`control.${key}` as MessageKey);
type Job = { job_id: string; label: string; status: string; work_id: string; elapsed_ms: number };
type Task = {
  id: string;
  kind: string;
  name: string;
  state: string;
  parent: string | null;
  elapsed_secs: number;
  steerable: boolean;
};
type Pool = { name: string; kind: string; metrics: unknown };
export function Runtime() {
  const controller = new AbortController();
  onCleanup(() => controller.abort());
  const [jobs, setJobs] = createSignal<Job[]>([]);
  const [tasks, setTasks] = createSignal<Task[]>([]);
  const [pools, setPools] = createSignal<Pool[]>([]);
  const [target, setTarget] = createSignal("");
  const [message, setMessage] = createSignal("");
  const [busy, setBusy] = createSignal(true);
  const [error, setError] = createSignal<unknown>();
  const [notice, setNotice] = createSignal("");
  const refresh = async () => {
    const [j, r, p] = await Promise.all([
      get<{ jobs: Job[] }>("/api/jobs", controller.signal),
      get<{ running: Task[]; unreaped: Task[] }>("/api/runtime/tasks", controller.signal),
      get<{ pools: Pool[] }>("/api/runtime/pools", controller.signal),
    ]);
    setJobs(j.jobs);
    setTasks([...r.running, ...r.unreaped]);
    setPools(p.pools);
  };
  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    setError(undefined);
    setNotice("");
    try {
      await work();
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause);
    } finally {
      setBusy(false);
    }
  };
  void run(refresh);
  const cancel = (job: Job) => {
    if (window.confirm(label("cancelConfirm")))
      void run(async () => {
        await post(
          `/api/jobs/${encodeURIComponent(job.job_id)}/cancel`,
          undefined,
          controller.signal,
        );
        await refresh();
      });
  };
  const kill = (id: string) => {
    if (window.confirm(label("killConfirm")))
      void run(async () => {
        const answer = await post<{ targets: { id: string; outcome: string }[] }>(
          `/api/runtime/tasks/${encodeURIComponent(id)}/kill?cascade=false`,
          undefined,
          controller.signal,
        );
        setNotice(answer.targets.map((row) => `${row.id}: ${row.outcome}`).join(" · "));
        await refresh();
      });
  };
  return (
    <div class="flex flex-col gap-4">
      <div class="flex flex-wrap gap-2">
        <Button disabled={busy()} onClick={() => void run(refresh)}>
          {label("refresh")}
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
      <Show when={notice()}>
        <p role="status">{notice()}</p>
      </Show>
      <Card class="flex flex-col gap-3">
        <h2>{label("jobs")}</h2>
        <For each={jobs()} fallback={<EmptyState />}>
          {(job) => (
            <div class="border-b border-line pb-2 flex flex-wrap justify-between gap-2">
              <div class="break-all">
                <p>
                  <bdi>{job.label}</bdi> · <bdi>{job.status}</bdi>
                </p>
                <p class="text-secondary">
                  <bdi>{job.job_id}</bdi> · <bdi>{job.work_id}</bdi> ·{" "}
                  <bdi>{job.elapsed_ms} ms</bdi>
                </p>
              </div>
              <Button
                variant="danger"
                disabled={busy() || job.status !== "running"}
                onClick={() => cancel(job)}
              >
                {label("cancel")}
              </Button>
            </div>
          )}
        </For>
      </Card>
      <Card class="flex flex-col gap-3">
        <h2>{label("tasks")}</h2>
        <For each={tasks()} fallback={<EmptyState />}>
          {(row) => (
            <div class="border-b border-line pb-2">
              <p>
                <bdi>{row.name}</bdi> · <bdi>{row.kind}</bdi> · <bdi>{row.state}</bdi>
              </p>
              <p class="text-secondary break-all">
                <bdi>{row.id}</bdi> · {label("parent")}: <bdi>{row.parent ?? "—"}</bdi> ·{" "}
                <bdi>{row.elapsed_secs}s</bdi>
              </p>
              <div class="flex gap-2">
                <Button disabled={busy() || !row.steerable} onClick={() => setTarget(row.id)}>
                  {label("steer")}
                </Button>
                <Button variant="danger" disabled={busy()} onClick={() => kill(row.id)}>
                  {label("kill")}
                </Button>
              </div>
            </div>
          )}
        </For>
      </Card>
      <Show when={target()}>
        <Card>
          <form
            class="flex flex-col gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              const id = target(),
                text = message().trim();
              if (busy() || !text || !tasks().some((row) => row.id === id && row.steerable)) return;
              void run(async () => {
                await post(
                  `/api/runtime/tasks/${encodeURIComponent(id)}/message`,
                  { message: text },
                  controller.signal,
                );
                setMessage("");
                setNotice(label("queued"));
                await refresh();
              });
            }}
          >
            <h2>
              {label("steer")} · <bdi>{target()}</bdi>
            </h2>
            <label>
              {label("message")}
              <textarea
                required
                class="prx-input w-full"
                value={message()}
                onInput={(e) => setMessage(e.currentTarget.value)}
              />
            </label>
            <Button type="submit" disabled={busy()}>
              {label("steer")}
            </Button>
          </form>
        </Card>
      </Show>
      <Card class="flex flex-col gap-3">
        <h2>{label("pools")}</h2>
        <For each={pools()} fallback={<EmptyState />}>
          {(row) => (
            <div>
              <p>
                <bdi>{row.name}</bdi> · <bdi>{row.kind}</bdi>
              </p>
              <pre dir="ltr" class="whitespace-pre-wrap break-all">
                {JSON.stringify(row.metrics, null, 2)}
              </pre>
            </div>
          )}
        </For>
      </Card>
    </div>
  );
}
