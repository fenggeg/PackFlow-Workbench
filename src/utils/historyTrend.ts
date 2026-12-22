import type {BuildHistoryRecord} from '../types/domain'

export interface DailyBuildStat {
  date: string
  total: number
  success: number
  failed: number
  cancelled: number
  averageDurationMs?: number
}

const dateKey = (date: Date) => {
  const year = date.getFullYear()
  const month = String(date.getMonth() + 1).padStart(2, '0')
  const day = String(date.getDate()).padStart(2, '0')
  return `${year}-${month}-${day}`
}

/** 最近 N 天（含今天）的每日构建统计，缺失日期补 0 */
export function buildDailyTrend(
  history: readonly BuildHistoryRecord[],
  days = 30,
  now = new Date(),
): DailyBuildStat[] {
  const safeDays = Math.max(1, Math.min(365, Math.floor(days)))
  const end = new Date(now.getFullYear(), now.getMonth(), now.getDate())
  type MutableDailyStat = DailyBuildStat & {durationSum: number; durationCount: number}
  const statsByDate = new Map<string, MutableDailyStat>()
  const result: MutableDailyStat[] = []
  for (let offset = safeDays - 1; offset >= 0; offset -= 1) {
    const date = new Date(end)
    date.setDate(end.getDate() - offset)
    const key = dateKey(date)
    const stat: MutableDailyStat = {
      date: key,
      total: 0,
      success: 0,
      failed: 0,
      cancelled: 0,
      durationSum: 0,
      durationCount: 0,
    }
    statsByDate.set(key, stat)
    result.push(stat)
  }

  for (const record of history) {
    const created = new Date(record.createdAt)
    if (Number.isNaN(created.getTime())) continue
    const key = dateKey(created)
    const stat = statsByDate.get(key)
    if (!stat) continue
    stat.total += 1
    if (record.status === 'SUCCESS') {
      stat.success += 1
      if (record.durationMs > 0) {
        stat.durationSum += record.durationMs
        stat.durationCount += 1
      }
    } else if (record.status === 'FAILED') {
      stat.failed += 1
    } else {
      stat.cancelled += 1
    }
  }

  return result.map((stat) => ({
    date: stat.date,
    total: stat.total,
    success: stat.success,
    failed: stat.failed,
    cancelled: stat.cancelled,
    averageDurationMs: stat.durationCount > 0
      ? Math.round(stat.durationSum / stat.durationCount)
      : undefined,
  }))
}

export interface ModuleDurationRank {
  label: string
  count: number
  averageMs: number
}

/** 最慢模块排行：按成功构建的平均耗时倒序 */
export function rankSlowestModules(
  history: readonly BuildHistoryRecord[],
  limit = 5,
): ModuleDurationRank[] {
  const byModule = new Map<string, {sum: number; count: number}>()
  for (const record of history) {
    if (record.status !== 'SUCCESS' || record.durationMs <= 0) continue
    const label = record.moduleArtifactId || record.modulePath || '全部项目'
    const current = byModule.get(label) ?? {sum: 0, count: 0}
    current.sum += record.durationMs
    current.count += 1
    byModule.set(label, current)
  }
  return [...byModule.entries()]
    .map(([label, value]) => ({
      label,
      count: value.count,
      averageMs: Math.round(value.sum / value.count),
    }))
    .sort((left, right) => right.averageMs - left.averageMs || left.label.localeCompare(right.label))
    .slice(0, limit)
}

/** 历史记录涉及的项目根路径（用于趋势面板的项目筛选） */
export function collectHistoryProjects(history: readonly BuildHistoryRecord[]): string[] {
  const projects = new Set<string>()
  for (const record of history) {
    if (record.projectRoot) projects.add(record.projectRoot)
  }
  return [...projects].sort((left, right) => left.localeCompare(right))
}
