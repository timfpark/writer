import type { Locator, Page } from "@playwright/test";
import { expect, expectAccessible, test, trackCreated } from "./fixtures";
import { readTextFile, restartService } from "./outside.js";

function unique(label: string): string {
  return `${label} ${crypto.randomUUID().slice(0, 8)}`;
}

function assistantPane(page: Page): Locator {
  return page.getByRole("complementary", { name: "Assistant" });
}

function transcript(page: Page): Locator {
  return assistantPane(page).getByRole("log", { name: "Conversation" });
}

function messageBox(page: Page): Locator {
  return assistantPane(page).getByRole("textbox", {
    name: "Message the assistant",
  });
}

async function openAssistant(page: Page) {
  const toggle = page
    .getByRole("banner")
    .getByRole("button", { name: /^Assistant/ });
  await expect(toggle).toBeVisible();
  if ((await toggle.getAttribute("aria-pressed")) !== "true") {
    await toggle.click();
  }
  await expect(assistantPane(page)).toBeVisible();
}

test("persists threads, snapshots, revival, deletions, and exports across reload and service restart", async ({
  page,
  servicePort,
}) => {
  const originalTitleA = unique("Harbor Draft");
  const renamedTitleA = unique("Harbor Revised");
  const titleB = unique("Tide Context");
  const titleC = unique("Deleted Scene");
  const folderTitle = unique("Act One");

  const originalProseA =
    "The lantern swayed above the harbor stones before dawn.";
  const editedProseA = "The iron lantern swayed above the quiet pier at dusk.";
  const contextProseB = "The November tide ebbs an hour before sunrise.";
  const deletedProseC = "Salt fog settled across the empty ferry slip.";

  const folderId = crypto.randomUUID();
  expect(
    (
      await page.request.post("/api/v1/folders", {
        data: {
          folderId,
          parentId: null,
          beforeId: null,
          title: folderTitle,
        },
      })
    ).status(),
  ).toBe(201);
  trackCreated(page, "folder", folderId);

  const docA = crypto.randomUUID();
  expect(
    (
      await page.request.post("/api/v1/documents", {
        data: {
          documentId: docA,
          parentId: null,
          beforeId: null,
          title: originalTitleA,
          markdown: `${originalProseA}\n`,
        },
      })
    ).status(),
  ).toBe(201);
  trackCreated(page, "document", docA);

  const docB = crypto.randomUUID();
  expect(
    (
      await page.request.post("/api/v1/documents", {
        data: {
          documentId: docB,
          parentId: null,
          beforeId: null,
          title: titleB,
          markdown: `${contextProseB}\n`,
        },
      })
    ).status(),
  ).toBe(201);
  trackCreated(page, "document", docB);

  const docC = crypto.randomUUID();
  expect(
    (
      await page.request.post("/api/v1/documents", {
        data: {
          documentId: docC,
          parentId: null,
          beforeId: null,
          title: titleC,
          markdown: `${deletedProseC}\n`,
        },
      })
    ).status(),
  ).toBe(201);
  trackCreated(page, "document", docC);

  // 1. Open Doc A, attach Doc B via + Context, and send Turn 1.
  await page.goto(`/documents/${docA}`);
  await expect(
    page.getByRole("textbox", { name: originalTitleA }),
  ).toBeVisible();
  await openAssistant(page);

  await assistantPane(page).getByRole("button", { name: "Context" }).click();
  const contextDialog = page.getByRole("dialog", {
    name: "Add documents to context",
  });
  await expect(contextDialog).toBeVisible();
  await contextDialog.getByRole("button", { name: new RegExp(titleB) }).click();
  await expect(contextDialog).toBeHidden();

  await messageBox(page).fill("How does the opening set the harbor mood?");
  await messageBox(page).press("Enter");
  await expect(transcript(page).getByText("What it read")).toHaveCount(1, {
    timeout: 10_000,
  });

  // 2. Rename Doc A, move it into Act One, and edit its content via the API
  //    (simulating real workspace changes), then reload to verify revival banner.
  expect(
    (
      await page.request.put(`/api/v1/documents/${docA}/title`, {
        data: { title: renamedTitleA },
      })
    ).status(),
  ).toBe(200);
  expect(
    (
      await page.request.put(`/api/v1/documents/${docA}/position`, {
        data: { parentId: folderId, beforeId: null },
      })
    ).status(),
  ).toBe(200);
  const docMetaRaw: unknown = await (
    await page.request.get(`/api/v1/documents/${docA}`)
  ).json();
  const baseRevision =
    typeof docMetaRaw === "object" &&
    docMetaRaw !== null &&
    "revision" in docMetaRaw &&
    typeof docMetaRaw.revision === "string"
      ? docMetaRaw.revision
      : "";
  expect(baseRevision).not.toBe("");
  expect(
    (
      await page.request.put(`/api/v1/documents/${docA}/content`, {
        data: { markdown: `${editedProseA}\n`, baseRevision },
      })
    ).status(),
  ).toBe(200);

  await page.reload();
  await expect(
    page.getByRole("textbox", { name: renamedTitleA }),
  ).toBeVisible();
  await openAssistant(page);
  await expect(
    assistantPane(page).getByText("Document edited since this chat"),
  ).toBeVisible({ timeout: 10_000 });
  await expectAccessible(page);

  // View text then opens the original pre-edit snapshot verbatim.
  await assistantPane(page)
    .getByRole("button", { name: "View text then" })
    .click();
  await expect(page.locator("[data-readonly-source]")).toHaveText(
    originalProseA,
  );
  await page.keyboard.press("Escape");

  // 3. Send Turn 2 against the edited draft -> adds Continuing divider.
  await messageBox(page).fill(
    "Does the revised iron lantern image work better?",
  );
  await messageBox(page).press("Enter");
  await expect(
    transcript(page).getByText("Continuing against the current draft"),
  ).toBeVisible({ timeout: 10_000 });
  await expect(transcript(page).getByText("What it read")).toHaveCount(2, {
    timeout: 10_000,
  });

  // 4. Start a second thread on Doc A, then permanently delete it inline.
  await assistantPane(page)
    .getByRole("button", { name: "New", exact: true })
    .click();
  await messageBox(page).fill("Disposable scratch chat");
  await messageBox(page).press("Enter");
  await expect(transcript(page).getByText("What it read")).toHaveCount(1, {
    timeout: 10_000,
  });
  await assistantPane(page)
    .getByRole("button", { name: "Delete chat" })
    .click();
  await assistantPane(page)
    .getByRole("button", { name: "Confirm delete" })
    .click();
  await expect(
    assistantPane(page).getByRole("heading", { name: "New chat", level: 2 }),
  ).toBeVisible();

  // 5. Chat on Doc C, then delete Doc C and Doc B (attached context doc).
  await page.goto(`/documents/${docC}`);
  await expect(page.getByRole("textbox", { name: titleC })).toBeVisible();
  await openAssistant(page);
  await messageBox(page).fill("Remember this ferry slip scene");
  await messageBox(page).press("Enter");
  await expect(transcript(page).getByText("What it read")).toHaveCount(1, {
    timeout: 10_000,
  });

  expect(
    (await page.request.delete(`/api/v1/documents/${docC}`)).status(),
  ).toBe(204);
  expect(
    (await page.request.delete(`/api/v1/documents/${docB}`)).status(),
  ).toBe(204);

  // 6. Restart the real writer-server process on the same data directory!
  const restarted = await restartService(servicePort);
  expect(restarted.pid).not.toBe(restarted.previousPid);

  // 7. Reopen Doc A after the service restart.
  await page.goto(`/documents/${docA}`);
  const editorA = page.getByRole("textbox", { name: renamedTitleA });
  await expect(editorA).toBeVisible();
  // Document text was untouched by thread deletion and restart.
  await expect(editorA).toContainText(editedProseA);

  await openAssistant(page);
  await expect(
    transcript(page).getByText("How does the opening set the harbor mood?"),
  ).toBeVisible({ timeout: 10_000 });
  await expect(
    transcript(page).getByText("Continuing against the current draft"),
  ).toBeVisible();
  await expect(
    transcript(page).getByText(
      "Does the revised iron lantern image work better?",
    ),
  ).toBeVisible();
  await expect(transcript(page).getByText("What it read")).toHaveCount(2);
  await expectAccessible(page);

  // Turn 1's What it read opens both Doc A's original pre-edit snapshot AND
  // deleted Doc B's snapshot verbatim.
  const disclosures = transcript(page).getByText("What it read");
  await disclosures.nth(0).click();
  await transcript(page)
    .getByRole("button", { name: new RegExp(originalTitleA) })
    .click();
  await expect(page.locator("[data-readonly-source]")).toHaveText(
    originalProseA,
  );
  await page.keyboard.press("Escape");

  await transcript(page)
    .getByRole("button", { name: new RegExp(titleB) })
    .click();
  await expect(page.locator("[data-readonly-source]")).toHaveText(
    contextProseB,
  );
  await page.keyboard.press("Escape");

  // Turn 2's What it read opens Doc A's edited snapshot verbatim.
  await disclosures.nth(1).click();
  await transcript(page)
    .getByRole("button", { name: new RegExp(renamedTitleA) })
    .click();
  await expect(page.locator("[data-readonly-source]")).toHaveText(editedProseA);
  await page.keyboard.press("Escape");

  // 8. Export the surviving thread as Markdown and JSON.
  const mdDownloadPromise = page.waitForEvent("download");
  await assistantPane(page)
    .getByRole("button", { name: "Export chat" })
    .click();
  await page.getByRole("menuitem", { name: "Markdown (.md)" }).click();
  const mdDownload = await mdDownloadPromise;
  expect(mdDownload.suggestedFilename()).toMatch(/\.md$/);
  const mdPath = await mdDownload.path();
  expect(mdPath).toBeTruthy();
  const mdText = readTextFile(mdPath);
  expect(mdText).toContain("How does the opening set the harbor mood?");
  expect(mdText).toContain("Continuing against the current draft");

  const jsonDownloadPromise = page.waitForEvent("download");
  await assistantPane(page)
    .getByRole("button", { name: "Export chat" })
    .click();
  await page
    .getByRole("menuitem", { name: "JSON with snapshots (.json)" })
    .click();
  const jsonDownload = await jsonDownloadPromise;
  expect(jsonDownload.suggestedFilename()).toMatch(/\.json$/);
  const jsonPath = await jsonDownload.path();
  expect(jsonPath).toBeTruthy();
  const parsedExport: unknown = JSON.parse(readTextFile(jsonPath));
  expect(typeof parsedExport === "object" && parsedExport !== null).toBe(true);
  const exportRecord =
    typeof parsedExport === "object" && parsedExport !== null
      ? Object.fromEntries(Object.entries(parsedExport))
      : {};
  expect(
    Array.isArray(exportRecord["turns"]) ? exportRecord["turns"].length : 0,
  ).toBe(2);
  expect(
    Array.isArray(exportRecord["snapshots"])
      ? exportRecord["snapshots"].length
      : 0,
  ).toBeGreaterThanOrEqual(3);

  // 9. Open Chats list: deleted scratch thread is gone for good, while deleted
  //    Doc C's thread stays under All chats marked Deleted document and opens
  //    View text then verbatim after the restart.
  await assistantPane(page)
    .getByRole("button", { name: /^Chats/ })
    .click();
  await expect(
    assistantPane(page).getByText("Disposable scratch chat"),
  ).toHaveCount(0);
  await expect(
    assistantPane(page).getByText(`${titleC} · Deleted document`),
  ).toBeVisible();
  await expectAccessible(page);

  await assistantPane(page)
    .getByRole("button", {
      name: new RegExp(`Remember this ferry slip scene.*${titleC}`),
    })
    .click();
  await expect(
    assistantPane(page).getByText(
      `This chat belongs to “${titleC}” (deleted document).`,
    ),
  ).toBeVisible();
  await assistantPane(page)
    .getByRole("button", { name: "View text then" })
    .click();
  await expect(page.locator("[data-readonly-source]")).toHaveText(
    deletedProseC,
  );
  await expectAccessible(page);
  await page.keyboard.press("Escape");
});

test("paginates This document and All chats with real service cursors", async ({
  page,
}) => {
  const title = unique("Paginated Draft");
  const docId = crypto.randomUUID();
  expect(
    (
      await page.request.post("/api/v1/documents", {
        data: {
          documentId: docId,
          parentId: null,
          beforeId: null,
          title,
          markdown: "Three threads will paginate across two pages.\n",
        },
      })
    ).status(),
  ).toBe(201);
  trackCreated(page, "document", docId);

  const threadTitles = [
    unique("First paged chat"),
    unique("Second paged chat"),
    unique("Third paged chat"),
  ];
  for (const threadTitle of threadTitles) {
    const threadId = crypto.randomUUID();
    expect(
      (
        await page.request.post("/api/v1/threads", {
          data: {
            threadId,
            documentId: docId,
            documentTitle: title,
            title: threadTitle,
          },
        })
      ).status(),
    ).toBe(201);
    trackCreated(page, "thread", threadId);
  }

  // Forward GET /api/v1/threads to the real service with limit=2 so the
  // service issues real opaque keyset cursors across two pages.
  await page.route("**/api/v1/threads*", async (route) => {
    if (route.request().method() !== "GET") {
      await route.continue();
      return;
    }
    const url = new URL(route.request().url());
    if (url.pathname !== "/api/v1/threads") {
      await route.continue();
      return;
    }
    url.searchParams.set("limit", "2");
    await route.continue({ url: url.toString() });
  });

  await page.goto(`/documents/${docId}`);
  await expect(page.getByRole("textbox", { name: title })).toBeVisible();
  await openAssistant(page);
  await assistantPane(page)
    .getByRole("button", { name: /^Chats/ })
    .click();

  const loadMoreDoc = assistantPane(page).getByRole("button", {
    name: "Load more chats for this document",
  });
  await expect(loadMoreDoc).toBeVisible();
  await loadMoreDoc.click();
  await expect(loadMoreDoc).toBeHidden();

  const loadMoreAll = assistantPane(page).getByRole("button", {
    name: "Load more chats",
  });
  await expect(loadMoreAll).toBeVisible();
  await loadMoreAll.click();
  await expect(loadMoreAll).toBeHidden();

  for (const threadTitle of threadTitles) {
    await expect(
      assistantPane(page)
        .getByRole("button", { name: new RegExp(threadTitle) })
        .first(),
    ).toBeVisible();
  }
  await expectAccessible(page);
});

async function readPauseWindowMs(page: Page): Promise<number> {
  const res = await page.request.get("/api/v1/pair-writer");
  expect(res.status()).toBe(200);
  const body: unknown = await res.json();
  if (
    typeof body === "object" &&
    body !== null &&
    "power" in body &&
    typeof body.power === "object" &&
    body.power !== null &&
    "pauseWindowMs" in body.power &&
    typeof body.power.pauseWindowMs === "number"
  ) {
    return body.power.pauseWindowMs;
  }
  throw new Error("pair-writer response missing power.pauseWindowMs");
}

test("auto-pauses on low battery from the real service, sends no reviews while keeping Chat available, and resumes via Resume anyway", async ({
  page,
  servicePort,
}) => {
  test.setTimeout(90_000);
  const title = unique("Battery Draft");
  const docId = crypto.randomUUID();
  const prose = [
    "The harbor felt very dark beneath the low pier as November fog rolled across the granite seawall.",
    "Salt spray drifted over the mooring posts while the tide ebbed past the timber pilings below the stone stairs.",
    "Along the breakwater, harbor buoys clanged softly between swells while gray clouds gathered over the channel.",
    "Inside the watchtower room, Mara sorted brass charts and coil lines beside a tin mug of lukewarm tea.",
    "Far beyond the outer point, a solitary ferry horn echoed across dark water before fading into quiet drizzle.",
    "Dry oak planks creaked under her boots as she checked the iron shutter latch and trimmed the spare wick.",
    "Down on the quay, empty crates leaned against brick arches waiting for morning crates of salt fish.",
    "Wind tugged at canvas tarps tied along the slipway, rattling steel rings bolted into wet mortar.",
    "Out across the channel, red marker lights blinked steadily above shallow shoals where fishing sloops anchored overnight.",
    "Under arched rafters, dry pine kindling crackled inside an iron stove while rainwater drummed steadily along slate eaves.",
  ].join("\n\n");

  expect(
    (
      await page.request.post("/api/v1/documents", {
        data: {
          documentId: docId,
          parentId: null,
          beforeId: null,
          title,
          markdown: `${prose}\n`,
        },
      })
    ).status(),
  ).toBe(201);
  trackCreated(page, "document", docId);

  try {
    // Verify the real production pause-window defaults from power.rs when no
    // scripted pause-window override is set: 2,600 ms AC and 12,000 ms battery.
    await restartService(servicePort, {
      WRITER_SCRIPTED_POWER: "ac",
      WRITER_SCRIPTED_PAUSE_WINDOW_MS: "",
    });
    expect(await readPauseWindowMs(page)).toBe(2_600);

    await restartService(servicePort, {
      WRITER_SCRIPTED_POWER: "low-battery",
      WRITER_SCRIPTED_PAUSE_WINDOW_MS: "",
    });
    expect(await readPauseWindowMs(page)).toBe(12_000);

    // Restart in low-battery mode using e2e-service.js's short scripted pause
    // window so the browser auto-pause and Resume anyway flow runs quickly.
    await restartService(servicePort, {
      WRITER_SCRIPTED_POWER: "low-battery",
    });
    const pauseWindowMs = await readPauseWindowMs(page);

    let reviewRequests = 0;
    page.on("request", (req) => {
      if (
        req.method() === "POST" &&
        req.url().includes(`/api/v1/documents/${docId}/reviews`)
      ) {
        reviewRequests += 1;
      }
    });

    await page.goto(`/documents/${docId}`);
    const editor = page.getByRole("textbox", { name: title });
    await expect(editor).toBeVisible();
    await openAssistant(page);

    await expect(
      assistantPane(page).getByText("Auto-paused on low battery"),
    ).toBeVisible({ timeout: 10_000 });
    const resumeAnyway = assistantPane(page).getByRole("button", {
      name: "Resume anyway",
    });
    await expect(resumeAnyway).toBeVisible();
    await expectAccessible(page);

    // Edit the document and wait past the active pause window: zero reviews leave!
    await editor.locator("p").first().click();
    await page.keyboard.press("End");
    await page.keyboard.type(" Still dark.");
    await page.waitForTimeout(pauseWindowMs + 350);
    expect(reviewRequests).toBe(0);

    // Chat remains available while auto-paused on low battery.
    await assistantPane(page).getByRole("tab", { name: /^Chat/ }).click();
    await messageBox(page).fill("How is the opening atmosphere?");
    await messageBox(page).press("Enter");
    await expect(transcript(page).getByText("What it read")).toBeVisible({
      timeout: 10_000,
    });
    expect(reviewRequests).toBe(0);

    // Activate Resume anyway from the keyboard -> status clears auto-pause,
    // keeps the battery indicator, persists resumeAnyway=true, and sends the
    // queued review once the pause window elapses.
    await resumeAnyway.focus();
    await page.keyboard.press("Enter");
    await expect(
      assistantPane(page).getByRole("button", { name: "Pause" }),
    ).toBeVisible({ timeout: 5_000 });
    await expect(assistantPane(page).getByText(/On battery/)).toBeVisible();
    await expectAccessible(page);
    await expect
      .poll(() => reviewRequests, { timeout: 10_000 })
      .toBeGreaterThanOrEqual(1);
  } finally {
    await page.request
      .put("/api/v1/pair-writer/pause", {
        data: { paused: false, resumeAnyway: false },
      })
      .catch(() => {});
    await restartService(servicePort, {});
  }
});

test("switches conversation model at runtime, rejects unpulled tags, warns on memory, and survives reload and restart", async ({
  page,
  servicePort,
}) => {
  test.setTimeout(90_000);
  const title = unique("Model Switch Draft");
  const docId = crypto.randomUUID();
  expect(
    (
      await page.request.post("/api/v1/documents", {
        data: {
          documentId: docId,
          parentId: null,
          beforeId: null,
          title,
          markdown:
            "The copper kettle whistled on the iron stove while rain tapped the slate roof.\n",
        },
      })
    ).status(),
  ).toBe(201);
  trackCreated(page, "document", docId);

  try {
    await page.goto(`/documents/${docId}`);
    await expect(page.getByRole("textbox", { name: title })).toBeVisible();
    await openAssistant(page);

    // 1. Open Model settings from the assistant status bar.
    await assistantPane(page)
      .getByRole("button", { name: "Model settings" })
      .click();
    const dialog = page.getByRole("dialog", { name: "Model settings" });
    await expect(dialog).toBeVisible();
    await expectAccessible(page);

    // 2. Switch Conversation model to an ADR 0010 measured pulled model via the Select.
    const convSection = dialog.getByRole("region", { name: "Conversation" });
    const convSelect = convSection.getByRole("button", {
      name: /Conversation model/i,
    });
    await convSelect.click();
    const qwenOption = page.getByRole("option", {
      name: /qwen3\.8:27b-mlx.*ADR 0010 measured/i,
    });
    await expect(qwenOption).toBeVisible();
    await qwenOption.click();
    await expect(convSelect).toContainText("qwen3.8:27b-mlx");
    await expect(
      convSection.locator("p", {
        hasText:
          /ADR 0010 measured · 15\.0 GB peak · 15\.1 s first token · 48 tok\/s/,
      }),
    ).toBeVisible();

    // 3. Try to apply an unpulled model tag -> rejected with a clear reason, active model stays qwen3.8:27b-mlx.
    const tagInput = dialog.getByRole("textbox", { name: "Model tag" });
    await tagInput.fill("missing-model:99b");
    await dialog.getByRole("button", { name: "Apply" }).click();
    const alert = dialog.getByRole("alert");
    await expect(alert).toBeVisible();
    await expect(alert).toContainText("missing-model:99b");
    await expect(convSelect).toContainText("qwen3.8:27b-mlx");
    await expectAccessible(page);

    await dialog.getByRole("button", { name: "Close" }).click();
    await expect(dialog).toBeHidden();

    // 4. Send a chat message immediately without restarting -> What it read records qwen3.8:27b-mlx.
    await messageBox(page).fill("How is the rhythm of this opening sentence?");
    await messageBox(page).press("Enter");
    await expect(transcript(page).getByText("What it read")).toHaveCount(1, {
      timeout: 10_000,
    });
    await transcript(page).getByText("What it read").click();
    await expect(
      transcript(page).getByText("Model: qwen3.8:27b-mlx"),
    ).toBeVisible();

    // 5. Reload the browser -> choice persists.
    await page.reload();
    await expect(page.getByRole("textbox", { name: title })).toBeVisible();
    await openAssistant(page);
    await assistantPane(page)
      .getByRole("button", { name: "Model settings" })
      .click();
    await expect(
      page
        .getByRole("dialog", { name: "Model settings" })
        .getByRole("button", { name: /Conversation model/i }),
    ).toContainText("qwen3.8:27b-mlx");
    await page.keyboard.press("Escape");

    // 6. Restart the real writer-server on the same data directory with 16 GB simulated RAM
    //    -> choice survives restart AND ADR 0010 memory warning displays for the 15 GB model on 16 GB RAM.
    const restarted = await restartService(servicePort, {
      WRITER_SCRIPTED_MEMORY_GB: "16",
    });
    expect(restarted.pid).not.toBe(restarted.previousPid);

    await page.reload();
    await expect(page.getByRole("textbox", { name: title })).toBeVisible();
    await openAssistant(page);

    // Open Model settings from the header Profile menu as well.
    await page
      .getByRole("banner")
      .getByRole("button", { name: "Profile" })
      .click();
    await page.getByRole("menuitem", { name: /Model settings/i }).click();
    const afterRestartDialog = page.getByRole("dialog", {
      name: "Model settings",
    });
    await expect(afterRestartDialog).toBeVisible();
    await expect(
      afterRestartDialog.getByRole("button", { name: /Conversation model/i }),
    ).toContainText("qwen3.8:27b-mlx");
    await expect(
      afterRestartDialog.getByText(/Machine memory: 16 GB/),
    ).toBeVisible();
    await expect(
      afterRestartDialog.getByText(/exceeds this 16 GB machine/i).first(),
    ).toBeVisible();
    await expectAccessible(page);
    await page.keyboard.press("Escape");

    // Send a second turn after restart -> still uses persisted qwen3.8:27b-mlx.
    await messageBox(page).fill("Does the kettle image carry enough tension?");
    await messageBox(page).press("Enter");
    await expect(transcript(page).getByText("What it read")).toHaveCount(2, {
      timeout: 10_000,
    });
    await transcript(page).getByText("What it read").nth(1).click();
    await expect(
      transcript(page).getByText("Model: qwen3.8:27b-mlx"),
    ).toHaveCount(2);
  } finally {
    await page.request
      .put("/api/v1/pair-writer/models", {
        data: {
          conversation: "scripted-pair-writer",
          pauseReview: "scripted-pair-writer",
          review: "scripted-pair-writer",
        },
      })
      .catch(() => {});
    await restartService(servicePort, {});
  }
});
