import {useMemo, useState} from 'react'
import {Card, CardContent, CardHeader, CardTitle} from '@/components/ui/card'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import {StatusPill} from '@/components/ui/status-pill'
import {useAppStore} from '@/store/useAppStore'
import {formatDuration} from '@/utils/buildStats'
import {
  buildDailyTrend,
  collectHistoryProjects,
  rankSlowestModules,
} from '@/utils/historyTrend'

const basenameOf = (path: string) => path.split(/[\\/]/).filter(Boolean).slice(-1)[0] ?? path

/** 历史趋势：近 30 天每日构建柱状图 + 最慢模块排行，按项目筛选 */
export function HistoryTrendPanel() {
  const history = useAppStore((state) => state.history)
  const [projectFilter, setProjectFilter] = useState('all')

  const projects = useMemo(() => collectHistoryProjects(history), [history])
  const filtered = useMemo(
    () => (projectFilter === 'all' ? history : history.filter((record) => record.projectRoot === projectFilter)),
    [history, projectFilter],
  )
  const trend = useMemo(() => buildDailyTrend(filtered, 30), [filtered])
  const slowest = useMemo(() => rankSlowestModules(filtered, 5), [filtered])

  const maxTotal = Math.max(1, ...trend.map((day) => day.total))
  const maxAverage = Math.max(1, ...slowest.map((item) => item.averageMs))
  const totalBuilds = trend.reduce((sum, day) => sum + day.total, 0)
  const totalSuccess = trend.reduce((sum, day) => sum + day.success, 0)
  const thirtyDaySuccessRate = totalBuilds > 0 ? Math.round((totalSuccess / totalBuilds) * 100) : undefined

  return (
    <Card className="mb-3">
      <CardHeader className="flex-row flex-wrap items-center justify-between gap-2 space-y-0">
        <CardTitle>构建趋势（近 30 天）</CardTitle>
        <div className="flex items-center gap-2">
          {thirtyDaySuccessRate !== undefined ? (
            <StatusPill tone={thirtyDaySuccessRate >= 80 ? 'success' : 'warning'}>
              成功率 {thirtyDaySuccessRate}%
            </StatusPill>
          ) : null}
          <Select value={projectFilter} onValueChange={setProjectFilter}>
            <SelectTrigger className="h-8 w-[180px]">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="all">全部项目</SelectItem>
              {projects.map((project) => (
                <SelectItem key={project} value={project}>
                  {basenameOf(project)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {filtered.length === 0 ? (
          <span className="text-[13px] text-[var(--muted-foreground)]">暂无构建记录，完成一次构建后这里会展示趋势。</span>
        ) : (
          <>
            <div className="flex gap-4">
              <div className="flex min-w-0 flex-1 flex-col gap-2">
                <div className="flex h-28 items-end gap-[2px] border-b border-[var(--border)] pb-1">
                  {trend.map((day) => {
                    const height = day.total > 0 ? Math.max(6, (day.total / maxTotal) * 100) : 0
                    const successHeight = day.total > 0 ? (day.success / day.total) * 100 : 0
                    const failedHeight = day.total > 0 ? (day.failed / day.total) * 100 : 0
                    const cancelledHeight = day.total > 0 ? (day.cancelled / day.total) * 100 : 0
                    return (
                      <div
                        key={day.date}
                        className="flex h-full min-w-0 flex-1 flex-col justify-end"
                        title={`${day.date}：共 ${day.total} 次（成功 ${day.success}，失败 ${day.failed}，停止 ${day.cancelled}）${day.averageDurationMs ? `，平均耗时 ${formatDuration(day.averageDurationMs)}` : ''}`}
                      >
                        {day.total > 0 ? (
                          <div className="flex w-full flex-col overflow-hidden rounded-t-[2px]" style={{height: `${height}%`}}>
                            {cancelledHeight > 0 ? (
                              <div className="w-full bg-[var(--warning)]" style={{height: `${cancelledHeight}%`}} />
                            ) : null}
                            {failedHeight > 0 ? (
                              <div className="w-full bg-[var(--error)]" style={{height: `${failedHeight}%`}} />
                            ) : null}
                            {successHeight > 0 ? (
                              <div className="w-full bg-[var(--success)]" style={{height: `${successHeight}%`}} />
                            ) : null}
                          </div>
                        ) : null}
                      </div>
                    )
                  })}
                </div>
                <div className="flex justify-between text-[11px] text-[var(--muted-foreground)]">
                  <span>{trend[0]?.date}</span>
                  <span>{trend[trend.length - 1]?.date}</span>
                </div>
                <div className="flex flex-wrap items-center gap-3 text-[11px] text-[var(--muted-foreground)]">
                  <span className="flex items-center gap-1"><i className="inline-block size-2 rounded-full bg-[var(--success)]" />成功</span>
                  <span className="flex items-center gap-1"><i className="inline-block size-2 rounded-full bg-[var(--error)]" />失败</span>
                  <span className="flex items-center gap-1"><i className="inline-block size-2 rounded-full bg-[var(--warning)]" />已停止</span>
                  <span>共 {totalBuilds} 次构建</span>
                </div>
              </div>
              <div className="flex w-[240px] shrink-0 flex-col gap-1.5">
                <span className="text-[12px] font-medium">最慢模块排行</span>
                {slowest.length === 0 ? (
                  <span className="text-[12px] text-[var(--muted-foreground)]">暂无成功构建样本</span>
                ) : (
                  <ul className="m-0 flex list-none flex-col gap-1.5 p-0">
                    {slowest.map((item) => (
                      <li key={item.label} className="flex flex-col gap-0.5">
                        <div className="flex items-center justify-between gap-2 text-[12px]">
                          <span className="min-w-0 truncate" title={item.label}>{item.label}</span>
                          <span className="shrink-0 font-[family-name:var(--font-mono)] text-[11px] text-[var(--muted-foreground)]">
                            {formatDuration(item.averageMs)}
                          </span>
                        </div>
                        <div className="h-1.5 overflow-hidden rounded-full bg-[var(--muted)]">
                          <div
                            className="h-full rounded-full bg-[var(--foreground)]/60"
                            style={{width: `${Math.max(4, (item.averageMs / maxAverage) * 100)}%`}}
                          />
                        </div>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </div>
          </>
        )}
      </CardContent>
    </Card>
  )
}
