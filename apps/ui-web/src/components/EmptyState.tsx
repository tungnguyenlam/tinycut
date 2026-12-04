import { Show, type Component, type JSX } from "solid-js";

interface EmptyStateProps {
  icon: JSX.Element;
  title: string;
  hint: string;
  action?: JSX.Element;
}

/**
 * Shared designed empty state for inspector list bodies. Keeps panes from
 * rendering as blank voids when there is no data yet or filters match nothing.
 */
export const EmptyState: Component<EmptyStateProps> = (props) => (
  <div class="tc-empty" role="note">
    <div class="tc-empty__icon">{props.icon}</div>
    <div class="tc-empty__title">{props.title}</div>
    <div class="tc-empty__hint">{props.hint}</div>
    <Show when={props.action}>
      <div class="tc-empty__action">{props.action}</div>
    </Show>
  </div>
);