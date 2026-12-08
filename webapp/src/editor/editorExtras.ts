import type { Editor } from "@tiptap/core";
import attachActivityPlugin from "./activityPlugin";
import { LinkDialog, type LinkTarget } from "./LinkDialog";

export function applyLink(
  editor: Editor,
  link: LinkTarget,
  href: string,
): boolean {
  const chain = editor
    .chain()
    .focus()
    .setTextSelection({ from: link.from, to: link.to });
  if (link.isLink) chain.extendMarkRange("link");
  if (link.from === link.to && !link.isLink) {
    return chain
      .insertContent({
        type: "text",
        text: href,
        marks: [{ type: "link", attrs: { href } }],
      })
      .run();
  }
  return chain.setLink({ href }).run();
}

export function removeLink(editor: Editor, link: LinkTarget): void {
  editor
    .chain()
    .focus()
    .setTextSelection({ from: link.from, to: link.to })
    .extendMarkRange("link")
    .unsetLink()
    .run();
}

export { attachActivityPlugin, LinkDialog };
