import { pinyin } from 'pinyin-pro';
import type { Project, ProjectGroup } from '../types';
import { getRunnableProjectScripts } from './projectCommands';

interface Spelling {
  full: string;
  initials: string;
  boundaries: Set<number>;
}

interface Field {
  value: string;
  spelling?: Spelling;
}

export interface ProjectSearchEntry {
  name: Field;
  path: Field;
  labels: Field[];
  description: Field;
  commands: Map<string, Field>;
}

export function compactSearchText(text: string): string {
  return text.toLowerCase().replace(/[\s._\-/:\\]+/g, '');
}

export function projectSearchTerms(query: string): string[] {
  return query.trim().split(/\s+/).filter(Boolean).map(word => compactSearchText(word) || word);
}

const pinyinCache = new Map<string, Spelling>();

function field(text: string): Field {
  const value = compactSearchText(text);
  if (!/\p{Script=Han}/u.test(text)) return { value };
  let spelling = pinyinCache.get(text);
  if (!spelling) {
    const syllables = pinyin(text, { toneType: 'none', type: 'array' });
    spelling = { full: '', initials: '', boundaries: new Set([0]) };
    for (const syllable of syllables) {
      const part = compactSearchText(syllable);
      if (!part) continue;
      spelling.full += part;
      spelling.initials += part[0];
      spelling.boundaries.add(spelling.full.length);
    }
    if (pinyinCache.size >= 4096) pinyinCache.clear();
    pinyinCache.set(text, spelling);
  }
  return { value, spelling };
}

// sh 是“沙盒”的首字母，不能因“山洞”的全拼以 sh 开头就命中。
function matchesPinyin({ spelling }: Field, term: string): boolean {
  if (!spelling) return false;
  const { initials, full, boundaries } = spelling;
  if (initials.includes(term)) return true;
  for (let i = full.indexOf(term); i >= 0; i = full.indexOf(term, i + 1)) {
    if (boundaries.has(i) && boundaries.has(i + term.length)) return true;
  }
  return false;
}

function includes(field: Field, term: string): boolean {
  return field.value.includes(term) || matchesPinyin(field, term);
}

// 共享索引只保存可搜索的字段，命令正文仅由快速搜索单独读取。
export function buildProjectSearchEntry(project: Project, groupName = ''): ProjectSearchEntry {
  const commands = new Map<string, Field>();
  for (const script of getRunnableProjectScripts(project)) commands.set(script, field(script));
  for (const { name } of project.customCommands ?? []) commands.set(name, field(name));
  return {
    name: field(project.name),
    path: field(project.path),
    labels: [groupName, ...(project.tags ?? [])].map(field),
    description: field(project.description ?? ''),
    commands,
  };
}

export function buildProjectSearchIndex(projects: readonly Project[], groups: readonly ProjectGroup[]) {
  const names = new Map(groups.map(group => [group.id, group.name]));
  const index = new Map<string, ProjectSearchEntry>();
  for (const project of projects) {
    index.set(project.id, buildProjectSearchEntry(project, project.groupId ? names.get(project.groupId) : undefined));
  }
  return index;
}

function nameScore(name: string, term: string): number {
  if (name === term) return 0;
  if (name.startsWith(term)) return 1;
  return name.includes(term) ? 2 : Infinity;
}

function metadataScore(entry: ProjectSearchEntry, term: string): number {
  const score = nameScore(entry.name.value, term);
  if (score !== Infinity) return score;
  if (entry.labels.some(label => label.value.includes(term))) return 3;
  if (entry.path.value.includes(term)) return 4;
  if (matchesPinyin(entry.name, term) || matchesPinyin(entry.path, term)
    || entry.labels.some(label => matchesPinyin(label, term))) return 5;
  if (includes(entry.description, term)) return 6;
  return Infinity;
}

// 每个词都必须命中，允许分属不同字段。同分时保留项目原顺序。
function projectScore(entry: ProjectSearchEntry, terms: readonly string[]): number {
  let score = 0;
  for (const term of terms) {
    let best = metadataScore(entry, term);
    if (best === Infinity) {
      for (const command of entry.commands.values()) {
        if (includes(command, term)) {
          best = 7;
          break;
        }
      }
      if (best === Infinity) return Infinity;
    }
    score += best;
  }
  return score;
}

export function projectSearchEntryMatches(entry: ProjectSearchEntry, terms: readonly string[]): boolean {
  return projectScore(entry, terms) !== Infinity;
}

export function rankProjects(projects: readonly Project[], index: ReadonlyMap<string, ProjectSearchEntry>, terms: readonly string[]) {
  const matches: { project: Project; score: number }[] = [];
  const fullName = terms.join('');
  for (const project of projects) {
    const entry = index.get(project.id);
    if (!entry) continue;
    const score = entry.name.value === fullName ? 0 : projectScore(entry, terms);
    if (score !== Infinity) matches.push({ project, score });
  }
  return matches.sort((a, b) => a.score - b.score).map(match => match.project);
}

// 至少一个词要命中当前命令，其他词可由所属项目补齐，不能从另一条命令借词。
export function quickCommandScore(entry: ProjectSearchEntry, terms: readonly string[], name: string, body: string): number {
  const command = entry.commands.get(name);
  if (!command) return Infinity;
  let matched = false;
  let score = 0;
  for (const term of terms) {
    const nameMatch = nameScore(command.value, term);
    if (nameMatch !== Infinity) score += nameMatch;
    else if (matchesPinyin(command, term)) score += 3;
    else if (body.includes(term)) score += 4;
    else {
      const context = metadataScore(entry, term);
      if (context === Infinity) return Infinity;
      score += context;
      continue;
    }
    matched = true;
  }
  return matched ? score : Infinity;
}
