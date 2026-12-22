import {describe, expect, it} from 'vitest'
import {compareVersions, diffDependencySnapshots, hasDependencyChanges} from './dependencyDiff'
import type {DependencySnapshot} from '../types/domain'

const snapshotOf = (
  entries: Array<[string, string, string, string]>,
): DependencySnapshot => ({
  entries: entries.map(([moduleId, groupId, artifactId, version]) => ({
    moduleId,
    groupId,
    artifactId,
    version,
  })),
})

describe('dependencyDiff', () => {
  it('比较版本号', () => {
    expect(compareVersions('2.0.0', '1.9.9')).toBeGreaterThan(0)
    expect(compareVersions('1.0.0-SNAPSHOT', '1.0.0')).toBeLessThan(0)
    expect(compareVersions('1.2.3', '1.2.3')).toBe(0)
  })

  it('识别新增、移除、升级与降级', () => {
    const previous = snapshotOf([
      ['module-a', 'org.demo', 'common', '1.0.0'],
      ['module-a', 'org.demo', 'legacy', '1.0.0'],
      ['module-a', 'org.demo', 'downgrade', '2.0.0'],
      ['module-a', 'org.demo', 'same', '1.0.0'],
    ])
    const current = snapshotOf([
      ['module-a', 'org.demo', 'common', '1.1.0'],
      ['module-a', 'org.demo', 'downgrade', '1.5.0'],
      ['module-a', 'org.demo', 'new-lib', '1.0.0'],
      ['module-a', 'org.demo', 'same', '1.0.0'],
    ])

    const diff = diffDependencySnapshots(previous, current)

    expect(diff.added.map((item) => item.artifactId)).toEqual(['new-lib'])
    expect(diff.removed.map((item) => item.artifactId)).toEqual(['legacy'])
    expect(diff.upgraded.map((item) => `${item.artifactId}:${item.fromVersion}->${item.toVersion}`)).toEqual([
      'common:1.0.0->1.1.0',
    ])
    expect(diff.downgraded.map((item) => `${item.artifactId}:${item.fromVersion}->${item.toVersion}`)).toEqual([
      'downgrade:2.0.0->1.5.0',
    ])
    expect(hasDependencyChanges(diff)).toBe(true)
  })

  it('首次扫描无基线时不产生变化', () => {
    const diff = diffDependencySnapshots(undefined, snapshotOf([['m', 'g', 'a', '1.0']]))
    expect(diff.added).toHaveLength(1)
    expect(diff.removed).toHaveLength(0)
    expect(hasDependencyChanges(diffDependencySnapshots(undefined, {entries: []}))).toBe(false)
  })
})
