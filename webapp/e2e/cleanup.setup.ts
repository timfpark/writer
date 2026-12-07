import { test } from "./fixtures";

function isWorkspaceResponse(
  value: unknown,
): value is { items: { id: string; kind: string; parentId: string | null }[] } {
  return (
    typeof value === "object" &&
    value !== null &&
    "items" in value &&
    Array.isArray(value.items)
  );
}

// Removes items left by the navigator and history projects so persistence and
// responsiveness start from an empty workspace.
test("cleans up navigator and history test items", async ({ request }) => {
  const response = await request.get("/api/v1/workspace");
  if (!response.ok()) return;
  const body: unknown = await response.json();
  if (!isWorkspaceResponse(body)) return;
  for (const item of body.items) {
    if (item.parentId !== null) continue;
    const path =
      item.kind === "folder"
        ? `/api/v1/folders/${item.id}`
        : `/api/v1/documents/${item.id}`;
    await request.delete(path).catch(() => {});
  }
});
