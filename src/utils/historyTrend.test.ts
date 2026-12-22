import {describe, expect, it} from 'vitest'
import {buildDailyTrend, collectHistoryProjects, rankSlowestModules} from './historyTrend'
import type {BuildHistoryRecord} from '../types/domain'

const recordOf = (overrides: Partial<BuildHistoryRecord>): BuildHistoryRecord => ({
  id: Math.random().toString(36).slice(2),
  createdAt: '2026-12-20T10:00:00',
  projectRoot: 'D:/repo/a',
  modulePath: '',
  command: 'mvn package',
  status: 'SUCCESS',
  durationMs: 10_000,
  useMavenWrapper: false,
  ...overrides,
})

describe('historyTrend', () => {
  it('按天聚合最近 30 天并补齐空日期', () => {
    const now = new Date(2026, 11, 22)
    const history = [
      recordOf({createdAt: '2026-12-22T09:00:00', status: 'SUCCESS', durationMs: 10_000}),
      recordOf({createdAt: '2026-12-22T10:00:00', status: 'FAILED', durationMs: 5_000}),
      recordOf({createdAt: '2026-12-20T10:00:00', status: 'SUCCESS', durationMs: 20_000}),
      recordOf({createdAt: '2026-11-01T10:00:00', status: 'SUCCESS', durationMs: 1_000}),
    ]

    const trend = buildDailyTrend(history, 30, now)

    expect(trend).toHaveLength(30)
    expect(trend[0]?.date).toBe('2026-11-23')
    const today = trend[trend.length - 1]
    expect(today).toMatchObject({
      date: '2026-12-22',
      total: 2,
      success: 1,
      failed: 1,
      cancelled: 0,
      averageDurationMs: 10_000,
    })
    const dec20 = trend.find((item) => item.date === '2026-12-20')
    expect(dec20?.total).toBe(1)
  })

  it('统计最慢模块排行', () => {
    const history = [
      recordOf({moduleArtifactId: 'module-a', durationMs: 10_000}),
      recordOf({moduleArtifactId: 'module-a', durationMs: 20_000}),
      recordOf({moduleArtifactId: 'module-b', durationMs: 40_000}),
      recordOf({moduleArtifactId: 'module-c', durationMs: 50_000, status: 'FAILED'}),
    ]
    const ranking = rankSlowestModules(history, 5)
    expect(ranking.map((item) => item.label)).toEqual(['module-b', 'module-a'])
    expect(ranking[1]).toMatchObject({count: 2, averageMs: 15_000})
  })

  it('收集项目列表', () => {
    const projects = collectHistoryProjects([
      recordOf({projectRoot: 'D:/repo/b'}),
      recordOf({projectRoot: 'D:/repo/a'}),
      recordOf({projectRoot: 'D:/repo/b'}),
    ])
    expect(projects).toEqual(['D:/repo/a', 'D:/repo/b'])
  })
})
