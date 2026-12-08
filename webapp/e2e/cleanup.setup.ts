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

// Removes leftover workspace items after each navigator project and before
// persistence and responsiveness so later projects start from a clean tree.
test("cleans up leftover workspace items", async ({ request }) => {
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
