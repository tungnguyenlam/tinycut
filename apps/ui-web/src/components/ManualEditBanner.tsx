import type { Component, JSX } from "solid-js";
import { useStudio } from "../state";
import { IconEdit, IconLock } from "./Icons";

export const FeedbackConsentPill: Component = () => {
  const state = useStudio();

  const status = () => {
    if (state.project().is_nda_private) return "nda";
    return state.optInTelemetry() ? "on" : "off";
  };

  return (
    <button
      class={
        status() === "on"
          ? "tc-feedback-pill tc-feedback-pill--on"
          : status() === "nda"
            ? "tc-feedback-pill tc-feedback-pill--nda"
            : "tc-feedback-pill"
      }
      title={
        status() === "nda"
          ? "NDA Privacy Lock is ON — manual corrections are never collected"
          : status() === "on"
            ? "Opted in: PII-scrubbed manual corrections are queued locally to improve future models. Click to opt out."
            : "Opted out: manual edits stay 100% local and are never collected. Click to opt in."
      }
      onClick={(e) => {
        e.stopPropagation();
        if (status() === "nda") {
          state.closeOverlays();
          state.setShowPrivacyMenu(true);
          return;
        }
        void state.setTelemetryOptIn(!state.optInTelemetry());
      }}
    >
      {status() === "nda" ? (
        <>
          <IconLock />
          <span>NDA · No collection</span>
        </>
      ) : status() === "on" ? (
        <span>Model feedback: Opt-in ({state.pendingFeedbackCount()})</span>
      ) : (
        <span>Model feedback: Opt-out</span>
      )}
    </button>
  );
};

export const ManualEditBanner: Component<{
  hint: string;
  actions?: JSX.Element;
}> = (props) => {
  return (
    <div class="tc-manual-bar">
      <div class="tc-manual-bar__top">
        <span class="tc-manual-bar__label">
          <IconEdit />
          <span>Manual Edit Mode</span>
        </span>
        <FeedbackConsentPill />
      </div>
      <div class="tc-manual-bar__hint">{props.hint}</div>
      {props.actions && <div class="tc-manual-bar__actions">{props.actions}</div>}
    </div>
  );
};
