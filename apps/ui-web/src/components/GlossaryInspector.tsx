import { For, Show, createMemo, createSignal, type Component } from "solid-js";
import { commands, downloadTextWeb, isTauriRuntime } from "../bridge";
import { useStudio } from "../state";
import {
  buildGlossaryExport,
  formatGlossaryImportToast,
  mergeGlossaryImport,
  planGlossaryImport,
} from "../domainExt";
import {
  IconCheck,
  IconClose,
  IconEdit,
  IconGlossary,
  IconPlus,
  IconSearch,
} from "./Icons";
import { EmptyState } from "./EmptyState";
import { ManualEditBanner } from "./ManualEditBanner";

export const GlossaryInspector: Component = () => {
  const state = useStudio();
  const [search, setSearch] = createSignal("");
  const [spokenIn, setSpokenIn] = createSignal("");
  const [preferredIn, setPreferredIn] = createSignal("");
  const [editingKey, setEditingKey] = createSignal<string | null>(null);
  const [editSpoken, setEditSpoken] = createSignal("");
  const [editPreferred, setEditPreferred] = createSignal("");
  let importInput: HTMLInputElement | undefined;

  const filtered = createMemo(() => {
    const q = search().trim().toLowerCase();
    return state.glossary().filter(
      (e) =>
        !q ||
        e.spoken_variant.toLowerCase().includes(q) ||
        e.preferred_term.toLowerCase().includes(q)
    );
  });

  const promptPreview = createMemo(() => {
    const terms = state.glossary().map((e) => e.preferred_term);
    if (terms.length === 0) return "No glossary terms yet.";
    return `Glossary terms: ${terms.join(", ")}.`;
  });

  async function onAdd(): Promise<void> {
    const s = spokenIn().trim();
    const p = preferredIn().trim();
    if (!s || !p) {
      state.notify("warning", "Enter both a spoken variant and preferred term");
      return;
    }
    setSpokenIn("");
    setPreferredIn("");

    if (isTauriRuntime()) {
      try {
        const list = await commands.upsertGlossaryTerm(s, p);
        state.setGlossary(list);
        state.notify("success", `Saved to Glossary: ${s} → ${p}`);
      } catch (e) {
        state.notify("error", `Glossary save failed: ${String(e)}`);
        return;
      }
    } else {
      state.setGlossary((prev) => {
        const idx = prev.findIndex(
          (g) => g.spoken_variant.toLowerCase() === s.toLowerCase()
        );
        if (idx >= 0) {
          return prev.map((g, i) =>
            i === idx
              ? { ...g, preferred_term: p, hit_count: g.hit_count + 1 }
              : g
          );
        }
        return [
          ...prev,
          { spoken_variant: s, preferred_term: p, hit_count: 1 },
        ];
      });
      state.notify("success", `Added ${s} → ${p}`);
    }

    state.recordLabelCorrection({
      feature: "glossary",
      correction: "missing_label",
      machine_label: "asr_term",
      user_label: "glossary_term",
      machine_text: s,
      user_text: p,
      model_version: state.transcript().asr_model_version,
    });
  }

  async function onSaveEdit(origSpoken: string, origPreferred: string): Promise<void> {
    const nextSpoken = editSpoken().trim();
    const nextPreferred = editPreferred().trim();
    if (!nextSpoken || !nextPreferred) {
      state.notify("warning", "Spoken variant and preferred term must be non-empty");
      return;
    }
    setEditingKey(null);
    if (nextSpoken === origSpoken && nextPreferred === origPreferred) return;

    if (isTauriRuntime()) {
      try {
        if (nextSpoken.toLowerCase() !== origSpoken.toLowerCase()) {
          await commands.deleteGlossaryTerm(origSpoken);
        }
        const list = await commands.upsertGlossaryTerm(nextSpoken, nextPreferred);
        state.setGlossary(list);
      } catch (e) {
        state.notify("error", `Glossary update failed: ${String(e)}`);
        return;
      }
    } else {
      state.setGlossary((prev) =>
        prev.map((g) =>
          g.spoken_variant.toLowerCase() === origSpoken.toLowerCase()
            ? { ...g, spoken_variant: nextSpoken, preferred_term: nextPreferred }
            : g
        )
      );
    }

    state.recordLabelCorrection({
      feature: "glossary",
      correction: "text_fix",
      machine_label: origPreferred,
      user_label: nextPreferred,
      machine_text: nextSpoken,
      user_text: nextPreferred,
      model_version: state.transcript().asr_model_version,
    });
    state.notify("success", `Updated Glossary: ${nextSpoken} → ${nextPreferred}`);
  }

  async function onExport(): Promise<void> {
    const terms = state.glossary();
    if (terms.length === 0) {
      state.notify("warning", "Nothing to export — the glossary has no terms yet");
      return;
    }
    const payload = buildGlossaryExport(terms);
    if (isTauriRuntime()) {
      try {
        const picked = await commands.pickSavePath("tinycut-glossary.json", "json");
        if (!picked) return;
        const saved = await commands.saveTextFile(picked, payload);
        state.notify("success", `Exported ${terms.length} glossary term${terms.length === 1 ? "" : "s"} → ${saved}`);
      } catch (e) {
        state.notify("error", `Glossary export failed: ${String(e)}`);
      }
      return;
    }
    downloadTextWeb("tinycut-glossary.json", payload);
    state.notify("success", `Exported ${terms.length} glossary term${terms.length === 1 ? "" : "s"}`);
  }

  async function onImportFile(file: File): Promise<void> {
    let raw: string;
    try {
      raw = await file.text();
    } catch (e) {
      state.notify("error", `Could not read the glossary file: ${String(e)}`);
      return;
    }
    const plan = planGlossaryImport(raw, state.glossary());
    if (!plan.ok) {
      state.notify("error", `Glossary import failed: ${plan.error ?? "unknown error"}`);
      return;
    }
    if (isTauriRuntime()) {
      try {
        let list = state.glossary();
        for (const term of plan.accepted) {
          list = await commands.upsertGlossaryTerm(term.spoken_variant, term.preferred_term);
        }
        state.setGlossary(list);
      } catch (e) {
        state.notify("error", `Glossary import failed: ${String(e)}`);
        return;
      }
    } else {
      state.setGlossary((prev) => mergeGlossaryImport(prev, plan));
    }
    state.notify("success", formatGlossaryImportToast(plan));
  }

  return (
    <>
      <div class="tc-insp-header">
        <div class="tc-insp-header__title">
          <span>Personal Glossary</span>
          <span class="tc-insp-header__count tc-mono">
            {state.glossary().length}
          </span>
        </div>
        <button aria-label="Toggle Manual Edit Mode to fix existing glossary mappings or remove false terms"
          class={
            state.glossaryManualEdit()
              ? "tc-btn tc-btn--sm tc-btn--active"
              : "tc-btn tc-btn--ghost tc-btn--sm"
          }
          aria-pressed={state.glossaryManualEdit()}
          title="Toggle Manual Edit Mode to fix existing glossary mappings or remove false terms"
          onClick={() => {
            const next = !state.glossaryManualEdit();
            state.setGlossaryManualEdit(next);
            if (!next) setEditingKey(null);
          }}
        >
          <IconEdit />
          Manual
        </button>
      </div>

      <Show when={state.glossaryManualEdit()}>
        <ManualEditBanner hint="Edit or remove saved spoken-to-preferred mappings, or add missing domain terms." />
      </Show>

      <div class="tc-insp-toolbar">
        <div class="tc-search-wrap">
          <span class="tc-search-wrap__icon">
            <IconSearch />
          </span>
          <input
            class="tc-search-input"
            placeholder="Filter glossary terms…"
            value={search()}
            onFocus={() => state.setEditingText(true)}
            onBlur={() => state.setEditingText(false)}
            onInput={(e) => setSearch(e.currentTarget.value)}
          />
        </div>
        <button
          class="tc-btn tc-btn--ghost tc-btn--sm"
          title="Export all glossary terms to a JSON file"
          onClick={() => void onExport()}
        >
          Export
        </button>
        <button
          class="tc-btn tc-btn--ghost tc-btn--sm"
          title="Import glossary terms from a tinycut-glossary JSON file"
          onClick={() => importInput?.click()}
        >
          Import
        </button>
        <input
          ref={importInput}
          type="file"
          accept=".json,application/json"
          style="display:none"
          aria-label="Import glossary terms from a JSON file"
          onChange={(e) => {
            const file = e.currentTarget.files?.[0];
            e.currentTarget.value = "";
            if (file) void onImportFile(file);
          }}
        />
      </div>

      <div class="tc-insp-body">
        <div class="tc-insp-body--form">
          <div class="tc-group">
            <div class="tc-group__title">Teach New Term</div>
            <div class="tc-group__card">
              <div class="tc-form-row tc-form-row--stack">
                <div class="tc-grid-2">
                  <input
                    class="tc-input"
                    placeholder="Spoken (e.g. cơ sơ)"
                    value={spokenIn()}
                    onFocus={() => state.setEditingText(true)}
                    onBlur={() => state.setEditingText(false)}
                    onInput={(e) => setSpokenIn(e.currentTarget.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && !e.isComposing) void onAdd();
                    }}
                  />
                  <input
                    class="tc-input"
                    placeholder="Preferred (e.g. Cursor)"
                    value={preferredIn()}
                    onFocus={() => state.setEditingText(true)}
                    onBlur={() => state.setEditingText(false)}
                    onInput={(e) => setPreferredIn(e.currentTarget.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && !e.isComposing) void onAdd();
                    }}
                  />
                </div>
                <button class="tc-btn" onClick={() => void onAdd()}>
                  <IconPlus />
                  Add to Glossary
                </button>
              </div>
            </div>
          </div>

          <div class="tc-group">
            <div class="tc-group__title">Whisper initial_prompt</div>
            <div class="tc-prompt-box tc-mono">{promptPreview()}</div>
          </div>

          <div class="tc-group__title">
            <span>Saved Terms</span>
            <span class="tc-group__sub tc-mono">{filtered().length}</span>
          </div>
        </div>

        <div class="tc-insp-body--list">
          <Show
            when={filtered().length > 0}
            fallback={
              <EmptyState
                icon={<IconGlossary />}
                title={
                  state.glossary().length === 0
                    ? "No glossary terms yet"
                    : "No terms match the search"
                }
                hint={
                  state.glossary().length === 0
                    ? "Map how you actually speak to how it should appear on screen — terms are applied locally during subtitle cleanup."
                    : "Try a shorter search, or clear it to see all saved terms."
                }
                action={
                  state.glossary().length > 0 ? (
                    <button
                      class="tc-btn"
                      onClick={() => setSearch("")}
                    >
                      Clear search
                    </button>
                  ) : undefined
                }
              />
            }
          >
          <For each={filtered()}>
            {(entry) => {
              const rowKey = () => entry.spoken_variant.toLowerCase();
              const isEditingRow = () =>
                state.glossaryManualEdit() && editingKey() === rowKey();
              return (
                <div class={isEditingRow() ? "tc-row tc-row--active" : "tc-row"}>
                  <Show
                    when={isEditingRow()}
                    fallback={
                      <div class="tc-flex-between">
                        <div class="tc-flex-row">
                          <span class="tc-muted">{entry.spoken_variant}</span>
                          <span class="tc-muted">→</span>
                          <span>{entry.preferred_term}</span>
                        </div>
                        <div class="tc-flex-row tc-gap-1">
                          <span class="tc-form-row__sub tc-mono">
                            ×{entry.hit_count}
                          </span>
                          <Show when={state.glossaryManualEdit()}>
                            <button aria-label="Edit glossary mapping"
                              class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                              title="Edit glossary mapping"
                              onClick={() => {
                                setEditingKey(rowKey());
                                setEditSpoken(entry.spoken_variant);
                                setEditPreferred(entry.preferred_term);
                              }}
                            >
                              <IconEdit />
                            </button>
                          </Show>
                          <button
                            class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                            title="Remove term"
                            onClick={() => {
                              const s = entry.spoken_variant;
                              const p = entry.preferred_term;
                              if (isTauriRuntime()) {
                                void commands
                                  .deleteGlossaryTerm(s)
                                  .then((list) => {
                                    state.setGlossary(list);
                                    state.notify("info", `Removed '${s}'`);
                                  })
                                  .catch((e) =>
                                    state.notify("error", `Delete failed: ${String(e)}`)
                                  );
                              } else {
                                state.setGlossary((prev) =>
                                  prev.filter(
                                    (g) =>
                                      g.spoken_variant.toLowerCase() !== s.toLowerCase()
                                  )
                                );
                                state.notify("info", `Removed '${s}'`);
                              }
                              if (state.glossaryManualEdit()) {
                                state.recordLabelCorrection({
                                  feature: "glossary",
                                  correction: "false_label",
                                  machine_label: p,
                                  user_label: null,
                                  machine_text: s,
                                  model_version: state.transcript().asr_model_version,
                                });
                              }
                            }}
                          >
                            <IconClose />
                          </button>
                        </div>
                      </div>
                    }
                  >
                    <div class="tc-flex-row tc-gap-1">
                      <input
                        class="tc-input tc-grow"
                        value={editSpoken()}
                        onFocus={() => state.setEditingText(true)}
                        onBlur={() => state.setEditingText(false)}
                        onInput={(e) => setEditSpoken(e.currentTarget.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && !e.isComposing) {
                            void onSaveEdit(
                              entry.spoken_variant,
                              entry.preferred_term
                            );
                          }
                        }}
                      />
                      <span class="tc-muted">→</span>
                      <input
                        class="tc-input tc-grow"
                        value={editPreferred()}
                        onFocus={() => state.setEditingText(true)}
                        onBlur={() => state.setEditingText(false)}
                        onInput={(e) => setEditPreferred(e.currentTarget.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && !e.isComposing) {
                            void onSaveEdit(
                              entry.spoken_variant,
                              entry.preferred_term
                            );
                          }
                        }}
                      />
                      <button
                        class="tc-btn tc-btn--sm tc-btn--active tc-btn--icon"
                        title="Save term edit"
                        onClick={() =>
                          void onSaveEdit(
                            entry.spoken_variant,
                            entry.preferred_term
                          )
                        }
                      >
                        <IconCheck />
                      </button>
                      <button
                        class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                        title="Cancel edit"
                        onClick={() => setEditingKey(null)}
                      >
                        <IconClose />
                      </button>
                    </div>
                  </Show>
                </div>
              );
            }}
          </For>
          </Show>
        </div>
      </div>
    </>
  );
};
