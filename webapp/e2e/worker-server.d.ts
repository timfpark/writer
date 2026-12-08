export interface WorkerServer {
  readonly servicePort: number;
  readonly webappPort: number;
  readonly baseURL: string;
  outputCursor(): number;
  outputSince(cursor: number): string;
  stop(): Promise<void>;
}

export function startWorkerServer(options: {
  servicePort: number;
  webappPort: number;
  previewPort: number;
}): Promise<WorkerServer>;
