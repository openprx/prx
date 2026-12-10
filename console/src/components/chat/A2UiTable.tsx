import { ArrowDown, ArrowUp, ArrowUpDown, Download, Search } from "lucide";
import { createMemo, createSignal, For, Show } from "solid-js";
import { t } from "../../i18n";
import { type A2UiTableColumn, type A2UiTableSurface, tableToCsv } from "../../lib/a2ui";
import { cx } from "../../lib/cx";
import { Icon } from "../ui/icon";
import { toast } from "../ui/toast";

function formatCellValue(value: unknown): string {
  if (value === null || value === undefined) return "";
  if (typeof value === "string") return value;
  if (typeof value === "number") {
    return Number.isFinite(value) ? value.toLocaleString() : "";
  }
  if (typeof value === "boolean") return value ? "true" : "false";
  return JSON.stringify(value);
}

function alignClass(col: A2UiTableColumn): string {
  if (col.align === "end" || col.numeric) return "text-end";
  if (col.align === "center") return "text-center";
  return "text-start";
}

export function A2UiTableView(props: { surface: A2UiTableSurface }) {
  const [query, setQuery] = createSignal("");
  const [sortKey, setSortKey] = createSignal<string | null>(null);
  const [sortDir, setSortDir] = createSignal<"asc" | "desc">("asc");

  const columns = () => props.surface.data.columns;
  const rows = () => props.surface.data.rows;
  const showSearch = () =>
    props.surface.data.searchable === true ||
    (props.surface.data.searchable !== false && rows().length > 3);
  const canSort = () => props.surface.data.sortable !== false;
  const canExport = () => props.surface.data.exportable !== false && rows().length > 0;

  const filteredAndSorted = createMemo(() => {
    const q = query().trim().toLowerCase();
    const cols = columns();
    let list = rows();
    if (q) {
      list = list.filter((row) =>
        cols.some((col) => formatCellValue(row[col.key]).toLowerCase().includes(q)),
      );
    }
    const key = sortKey();
    if (!key) return list;
    const dir = sortDir() === "asc" ? 1 : -1;
    return list.slice().sort((a, b) => {
      const va = a[key];
      const vb = b[key];
      if (typeof va === "number" && typeof vb === "number") {
        return (va - vb) * dir;
      }
      const na = typeof va === "string" && va.trim() !== "" ? Number(va) : Number.NaN;
      const nb = typeof vb === "string" && vb.trim() !== "" ? Number(vb) : Number.NaN;
      if (Number.isFinite(na) && Number.isFinite(nb)) {
        return (na - nb) * dir;
      }
      return (
        formatCellValue(va).localeCompare(formatCellValue(vb), undefined, { numeric: true }) * dir
      );
    });
  });

  const toggleSort = (key: string) => {
    if (!canSort()) return;
    if (sortKey() === key) {
      if (sortDir() === "asc") setSortDir("desc");
      else {
        setSortKey(null);
        setSortDir("asc");
      }
    } else {
      setSortKey(key);
      setSortDir("asc");
    }
  };

  const exportCsv = () => {
    const csv = tableToCsv(columns(), filteredAndSorted());
    const blob = new Blob([csv], { type: "text/csv;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    const safeName = (props.surface.surface_id || "table").replace(/[^a-zA-Z0-9_-]+/g, "_");
    link.href = url;
    link.download = `${safeName}.csv`;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    toast(t("a2ui.exportedCsv"), "success");
  };

  return (
    <div class="grid gap-2.5">
      <Show when={showSearch() || canExport()}>
        <div class="flex flex-wrap items-center gap-2">
          <Show when={showSearch()}>
            <div class="relative min-w-44 flex-1">
              <span class="pointer-events-none absolute inset-y-0 start-2.5 flex items-center text-secondary">
                <Icon icon={Search} size={13} />
              </span>
              <input
                type="search"
                value={query()}
                onInput={(e) => setQuery(e.currentTarget.value)}
                placeholder={t("a2ui.searchTable")}
                aria-label={t("a2ui.searchTable")}
                class="prx-input w-full py-1.5 ps-8 pe-3 text-[0.8125rem]"
              />
            </div>
          </Show>
          <Show when={canExport()}>
            <button
              type="button"
              onClick={exportCsv}
              class="prx-button prx-button-secondary ms-auto min-h-8 px-2.5 py-1 text-[0.76rem]"
            >
              <Icon icon={Download} size={13} />
              <span>{t("a2ui.exportCsv")}</span>
            </button>
          </Show>
        </div>
      </Show>

      <div class="overflow-x-auto rounded-xl border border-line bg-bg/50">
        <table class="w-full border-collapse text-[0.82rem]">
          <thead>
            <tr class="border-b border-line bg-subtle/75 text-secondary">
              <For each={columns()}>
                {(col) => {
                  const active = () => sortKey() === col.key;
                  return (
                    <th
                      scope="col"
                      class={cx("px-3 py-2 font-medium whitespace-nowrap", alignClass(col))}
                    >
                      <Show when={canSort()} fallback={<span>{col.label}</span>}>
                        <button
                          type="button"
                          onClick={() => toggleSort(col.key)}
                          class={cx(
                            "inline-flex items-center gap-1 rounded px-0.5 transition-colors hover:text-primary",
                            active() && "text-primary",
                          )}
                        >
                          <span>{col.label}</span>
                          <Icon
                            icon={
                              active() ? (sortDir() === "asc" ? ArrowUp : ArrowDown) : ArrowUpDown
                            }
                            size={12}
                            class={active() ? "text-accent" : "opacity-45"}
                          />
                        </button>
                      </Show>
                    </th>
                  );
                }}
              </For>
            </tr>
          </thead>
          <tbody>
            <Show
              when={filteredAndSorted().length > 0}
              fallback={
                <tr>
                  <td
                    colspan={Math.max(1, columns().length)}
                    class="px-3 py-6 text-center text-[0.8rem] text-secondary"
                  >
                    {props.surface.data.empty_text ?? t("a2ui.emptyTable")}
                  </td>
                </tr>
              }
            >
              <For each={filteredAndSorted()}>
                {(row) => (
                  <tr class="border-b border-line/60 last:border-b-0 hover:bg-subtle/45">
                    <For each={columns()}>
                      {(col) => {
                        const isNum = () =>
                          col.numeric === true || typeof row[col.key] === "number";
                        return (
                          <td
                            class={cx(
                              "px-3 py-2 text-primary/95",
                              alignClass(col),
                              isNum() && "prx-tabular font-mono text-[0.79rem]",
                            )}
                          >
                            {formatCellValue(row[col.key])}
                          </td>
                        );
                      }}
                    </For>
                  </tr>
                )}
              </For>
            </Show>
          </tbody>
        </table>
      </div>

      <div class="flex items-center justify-between text-[0.74rem] text-secondary">
        <span class="prx-tabular">
          {t("a2ui.rowsCount", {
            shown: filteredAndSorted().length,
            total: rows().length,
          })}
        </span>
      </div>
    </div>
  );
}
