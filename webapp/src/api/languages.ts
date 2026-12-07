export interface DocumentLanguage {
  readonly tag: string;
  // Each language's own name (endonym), shown in the picker.
  readonly label: string;
}

export const defaultLanguage = "en";

export const documentLanguages: readonly DocumentLanguage[] = [
  { tag: "en", label: "English" },
  { tag: "es", label: "Español" },
];

export function languageName(tag: string): string {
  return documentLanguages.find((lang) => lang.tag === tag)?.label ?? tag;
}
