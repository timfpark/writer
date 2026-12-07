export type E2eTarget =
  | "chromium"
  | "webkit"
  | "ipad-portrait"
  | "ipad-landscape"
  | "persistence"
  | "responsiveness";

export const inCI: boolean;
export const throttle: number;
export const workers: number;
export const e2eTargets: readonly E2eTarget[];
