export function itemLocation(
  servicePort: number,
  itemId: string,
): string[] | undefined;
export function readTextFile(filePath: string): string;
export function writeDocumentFile(
  servicePort: number,
  documentId: string,
  markdown: string,
): void;
export function restartService(
  servicePort: number,
  envOverrides?: Record<string, string>,
): Promise<{ previousPid: number; pid: number }>;
