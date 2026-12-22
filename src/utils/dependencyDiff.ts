import type {DependencySnapshot, DependencySnapshotEntry} from '../types/domain'

export interface DependencyChange {
  moduleId: string
  groupId: string
  artifactId: string
  fromVersion?: string
  toVersion?: string
}

export interface DependencyDiff {
  added: DependencyChange[]
  removed: DependencyChange[]
  upgraded: DependencyChange[]
  downgraded: DependencyChange[]
}

const keyOf = (entry: DependencySnapshotEntry) =>
  `${entry.moduleId}\u0000${entry.groupId}:${entry.artifactId}`

/** 简单版本比较：数字段按数值比较，非数字修饰符（如 SNAPSHOT）低于正式版本 */
export function compareVersions(left: string, right: string): number {
  const leftParts = left.split(/[.-]/)
  const rightParts = right.split(/[.-]/)
  const length = Math.max(leftParts.length, rightParts.length)
  const tokenOf = (value: string | undefined): {numeric: boolean; number: number; text: string} => {
    if (value === undefined) return {numeric: true, number: 0, text: ''}
    const numberValue = Number(value)
    if (Number.isFinite(numberValue)) {
      return {numeric: true, number: numberValue, text: value}
    }
    return {numeric: false, number: 0, text: value}
  }
  for (let index = 0; index < length; index += 1) {
    const a = tokenOf(leftParts[index])
    const b = tokenOf(rightParts[index])
    if (a.numeric !== b.numeric) {
      // 数字段视为正式版本，非数字修饰符（预发布标识）更低
      return a.numeric ? 1 : -1
    }
    if (a.numeric) {
      if (a.number !== b.number) return a.number - b.number
    } else {
      const comparison = a.text.localeCompare(b.text)
      if (comparison !== 0) return comparison
    }
  }
  return 0
}

export function diffDependencySnapshots(
  previous: DependencySnapshot | undefined,
  current: DependencySnapshot | undefined,
): DependencyDiff {
  const before = new Map<string, DependencySnapshotEntry>()
  for (const entry of previous?.entries ?? []) before.set(keyOf(entry), entry)
  const after = new Map<string, DependencySnapshotEntry>()
  for (const entry of current?.entries ?? []) after.set(keyOf(entry), entry)

  const diff: DependencyDiff = {added: [], removed: [], upgraded: [], downgraded: []}
  for (const [key, entry] of after) {
    const old = before.get(key)
    if (!old) {
      diff.added.push({
        moduleId: entry.moduleId,
        groupId: entry.groupId,
        artifactId: entry.artifactId,
        toVersion: entry.version,
      })
      continue
    }
    if (old.version === entry.version) continue
    const change: DependencyChange = {
      moduleId: entry.moduleId,
      groupId: entry.groupId,
      artifactId: entry.artifactId,
      fromVersion: old.version,
      toVersion: entry.version,
    }
    if (compareVersions(entry.version, old.version) >= 0) {
      diff.upgraded.push(change)
    } else {
      diff.downgraded.push(change)
    }
  }
  for (const [key, entry] of before) {
    if (after.has(key)) continue
    diff.removed.push({
      moduleId: entry.moduleId,
      groupId: entry.groupId,
      artifactId: entry.artifactId,
      fromVersion: entry.version,
    })
  }
  const byArtifact = (a: DependencyChange, b: DependencyChange) =>
    a.moduleId.localeCompare(b.moduleId)
    || a.groupId.localeCompare(b.groupId)
    || a.artifactId.localeCompare(b.artifactId)
  diff.added.sort(byArtifact)
  diff.removed.sort(byArtifact)
  diff.upgraded.sort(byArtifact)
  diff.downgraded.sort(byArtifact)
  return diff
}

export const hasDependencyChanges = (diff: DependencyDiff): boolean =>
  diff.added.length + diff.removed.length + diff.upgraded.length + diff.downgraded.length > 0
