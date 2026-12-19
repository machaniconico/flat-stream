import { localSettings } from "./localSettings";
import { parseProject, serializeProject } from "./projectJson";

interface Collection {
  name: string;
  json: string;
}

const storage = localSettings("flat-stream.collections.v1");

function entries(): Collection[] {
  const value = storage.read();
  return Array.isArray(value) ? value.filter((item) =>
    typeof item?.name === "string" && item.name.trim() && typeof item.json === "string",
  ) : [];
}

export const listCollections = () => entries().map(({ name }) => name);

export function loadCollection(name: string): string {
  const item = entries().find((entry) => entry.name === name);
  if (!item) throw new Error("コレクションが見つかりません。");
  parseProject(item.json);
  return item.json;
}

export function saveCollection(rawName: string, json: string): boolean {
  const name = rawName.trim();
  if (!name) throw new Error("名前を入力してください。");
  const project = parseProject(json);
  if (project.stream_targets) json = serializeProject(project);
  return storage.write([{ name, json }, ...entries().filter((entry) => entry.name !== name)]);
}

export function duplicateCollection(name: string): boolean {
  const taken = new Set(listCollections());
  const base = `${name} のコピー`;
  let copy = base;
  for (let i = 2; taken.has(copy); i++) copy = `${base} ${i}`;
  return saveCollection(copy, loadCollection(name));
}

export function deleteCollection(name: string): boolean {
  return storage.write(entries().filter((entry) => entry.name !== name));
}
