// Ports used only by browser test runs, so a run never collides with the
// development servers on 8888 and 5180. All bind to loopback:
// - previewPort (5198) serves the built webapp/dist/ bundle via vite preview.
// - Each Playwright worker N runs an isolated writer-server on
//   baseServicePort + N (8898 + N) and a worker-scoped loopback HTTP proxy on
//   baseWorkerWebappPort + N (5199 + N) that proxies static assets to
//   previewPort and /api/ traffic to that worker's writer-server.
export const baseServicePort = 8898;
export const previewPort = 5198;
export const baseWorkerWebappPort = 5199;

export function servicePortForWorker(parallelIndex: number): number {
  return baseServicePort + parallelIndex;
}

export function webappPortForWorker(parallelIndex: number): number {
  return baseWorkerWebappPort + parallelIndex;
}
