import {Check, RotateCcw} from 'lucide-react'
import {useState} from 'react'
import {Button} from '@/components/ui/button'
import {Card, CardContent, CardHeader, CardTitle} from '@/components/ui/card'
import {Input} from '@/components/ui/input'
import {PageHeader} from '@/components/ui/page-header'
import {NavigationSettings} from '@/components/NavigationSettings/NavigationSettings'
import {api} from '@/services/tauri-api'
import {useAppStore} from '@/store/useAppStore'
import {useEnvironmentStore} from '@/store/useEnvironmentStore'
import {usePreferencesStore} from '@/store/usePreferencesStore'
import {useUpdateStore} from '@/store/useUpdateStore'
import {useThemeStore, type ThemeMode} from '@/store/useThemeStore'
import {describeError, notifyError, notifySuccess} from '@/store/useFeedbackStore'
import {formatBytes} from '@/utils/buildStats'
import {cn} from '@/lib/utils'

const parseClamped = (raw: string, fallback: number, min: number, max: number) => {
  const parsed = Number(raw)
  if (!Number.isFinite(parsed)) return fallback
  return Math.min(max, Math.max(min, Math.trunc(parsed)))
}

/** 设置行：标题 + 说明 + 右侧开关，样式与导航栏设置里的开关保持一致 */
function SwitchRow({
  title,
  description,
  checked,
  onChange,
}: {
  title: string
  description?: string
  checked: boolean
  onChange: (value: boolean) => void
}) {
  return (
    <div className="flex items-center justify-between gap-4 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] px-3 py-2.5">
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="text-[13px] font-medium text-[var(--foreground)]">{title}</span>
        {description ? (
          <span className="text-[12px] text-[var(--muted-foreground)]">{description}</span>
        ) : null}
      </div>
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        aria-label={title}
        onClick={() => onChange(!checked)}
        className={cn(
          'relative h-5 w-9 shrink-0 rounded-full transition-colors',
          checked ? 'bg-[var(--primary)]' : 'bg-[var(--border-strong)]',
        )}
      >
        <span
          className={cn(
            'absolute top-0.5 size-4 rounded-full bg-[var(--background)] transition-all',
            checked ? 'right-0.5' : 'left-0.5',
          )}
        />
      </button>
    </div>
  )
}

const themeOptions: Array<{value: ThemeMode; label: string}> = [
  {value: 'light', label: '浅色'},
  {value: 'dark', label: '深色'},
  {value: 'system', label: '跟随系统'},
]

export function SettingsPage() {
  const mode = useThemeStore((state) => state.mode)
  const setThemeMode = useThemeStore((state) => state.setMode)
  const logWrap = usePreferencesStore((state) => state.logWrap)
  const setLogWrap = usePreferencesStore((state) => state.setLogWrap)
  const logAutoScroll = usePreferencesStore((state) => state.logAutoScroll)
  const setLogAutoScroll = usePreferencesStore((state) => state.setLogAutoScroll)
  const desktopNotification = usePreferencesStore((state) => state.desktopNotification)
  const setDesktopNotification = usePreferencesStore((state) => state.setDesktopNotification)
  const completionSound = usePreferencesStore((state) => state.completionSound)
  const setCompletionSound = usePreferencesStore((state) => state.setCompletionSound)
  const autoCheckUpdate = usePreferencesStore((state) => state.autoCheckUpdate)
  const setAutoCheckUpdate = usePreferencesStore((state) => state.setAutoCheckUpdate)
  const resetPreferences = usePreferencesStore((state) => state.resetToDefault)
  const currentVersion = useUpdateStore((state) => state.currentVersion)
  const updateInfo = useUpdateStore((state) => state.update)
  const updateChecking = useUpdateStore((state) => state.checking)
  const checkUpdate = useUpdateStore((state) => state.checkUpdate)
  const openUpdateDialog = useUpdateStore((state) => state.openDialog)
  const [navOpen, setNavOpen] = useState(false)
  const environmentSettings = useEnvironmentStore((state) => state.environmentSettings)
  const updateEnvironment = useEnvironmentStore((state) => state.updateEnvironment)
  const projectRoot = useAppStore((state) => state.project?.rootPath)
  const [historyDraft, setHistoryDraft] = useState<string | null>(null)
  const [logRetentionDraft, setLogRetentionDraft] = useState<string | null>(null)
  const [buildLogLimitDraft, setBuildLogLimitDraft] = useState<string | null>(null)
  const [artifactRetentionDraft, setArtifactRetentionDraft] = useState<string | null>(null)
  const [cleanupBusy, setCleanupBusy] = useState(false)

  const historyLimit = environmentSettings?.historyLimit ?? 100
  const logRetentionDays = environmentSettings?.logRetentionDays ?? 30
  const buildLogLimit = environmentSettings?.buildLogLimit ?? 200
  const artifactRetentionDays = environmentSettings?.artifactRetentionDays ?? 30

  const saveRetentionSettings = async () => {
    const base = environmentSettings ?? {profiles: []}
    const saved = await updateEnvironment(
      {
        ...base,
        profiles: base.profiles ?? [],
        historyLimit: parseClamped(historyDraft ?? String(historyLimit), historyLimit, 10, 1000),
        logRetentionDays: parseClamped(
          logRetentionDraft ?? String(logRetentionDays),
          logRetentionDays,
          1,
          3650,
        ),
        buildLogLimit: parseClamped(
          buildLogLimitDraft ?? String(buildLogLimit),
          buildLogLimit,
          10,
          2000,
        ),
        artifactRetentionDays: parseClamped(
          artifactRetentionDraft ?? String(artifactRetentionDays),
          artifactRetentionDays,
          1,
          3650,
        ),
      },
      projectRoot,
    )
    if (!saved) return
    setHistoryDraft(null)
    setLogRetentionDraft(null)
    setBuildLogLimitDraft(null)
    setArtifactRetentionDraft(null)
    notifySuccess('清理策略已保存')
  }

  const cleanupArtifacts = async () => {
    if (!projectRoot || cleanupBusy) return
    setCleanupBusy(true)
    try {
      const days = parseClamped(
        artifactRetentionDraft ?? String(artifactRetentionDays),
        artifactRetentionDays,
        1,
        3650,
      )
      const result = await api.cleanupOldArtifacts(projectRoot, days)
      notifySuccess(
        '旧产物清理完成',
        `删除 ${result.removedCount} 个文件，释放 ${formatBytes(result.freedBytes)}`,
      )
    } catch (error) {
      notifyError('清理旧产物失败', describeError(error))
    } finally {
      setCleanupBusy(false)
    }
  }

  const cleanupLogs = async () => {
    if (cleanupBusy) return
    setCleanupBusy(true)
    try {
      const days = parseClamped(
        logRetentionDraft ?? String(logRetentionDays),
        logRetentionDays,
        1,
        3650,
      )
      const limit = parseClamped(
        buildLogLimitDraft ?? String(buildLogLimit),
        buildLogLimit,
        10,
        2000,
      )
      const removed = await api.cleanupLogs(days, limit)
      notifySuccess('日志清理完成', `删除 ${removed} 个日志文件`)
    } catch (error) {
      notifyError('清理日志失败', describeError(error))
    } finally {
      setCleanupBusy(false)
    }
  }

  return (
    <section className="mx-auto w-full max-w-[1180px] p-4 lg:p-6">
      <PageHeader title="设置" description="个性化工作台行为，偏好自动保存在本机。" />
      <div className="grid items-start gap-3 lg:grid-cols-2">
        <div className="flex flex-col gap-3">
        <Card>
          <CardHeader>
            <CardTitle>外观</CardTitle>
          </CardHeader>
          <CardContent className="flex flex-col gap-2.5">
            <div className="flex items-center justify-between gap-4 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] px-3 py-2.5">
              <div className="flex min-w-0 flex-col gap-0.5">
                <span className="text-[13px] font-medium text-[var(--foreground)]">主题</span>
                <span className="text-[12px] text-[var(--muted-foreground)]">跟随系统时自动切换浅色 / 深色</span>
              </div>
              <div className="flex shrink-0 items-center gap-1">
                {themeOptions.map((option) => (
                  <Button
                    key={option.value}
                    variant={mode === option.value ? 'primary' : 'ghost'}
                    size="sm"
                    onClick={() => setThemeMode(option.value)}
                    aria-pressed={mode === option.value}
                  >
                    {mode === option.value ? <Check className="size-3.5" /> : null}
                    {option.label}
                  </Button>
                ))}
              </div>
            </div>
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle>构建日志</CardTitle>
          </CardHeader>
          <CardContent className="flex flex-col gap-2.5">
            <SwitchRow
              title="日志自动换行"
              description="长行折行显示，保留原始对齐时可通过日志工具栏临时切换"
              checked={logWrap}
              onChange={setLogWrap}
            />
            <SwitchRow
              title="自动滚动跟随"
              description="有新输出时自动滚到日志底部；向上翻阅会自动暂停跟随"
              checked={logAutoScroll}
              onChange={setLogAutoScroll}
            />
          </CardContent>
        </Card>

        </div>
        <div className="flex flex-col gap-3">
        <Card>
          <CardHeader>
            <CardTitle>通知与提醒</CardTitle>
          </CardHeader>
          <CardContent className="flex flex-col gap-2.5">
            <SwitchRow
              title="构建结束系统通知"
              description="打包完成或失败时发送系统通知（需要允许通知权限）"
              checked={desktopNotification}
              onChange={setDesktopNotification}
            />
            <SwitchRow
              title="构建结束提示音"
              description="完成播放高音提示，失败播放低音提示"
              checked={completionSound}
              onChange={setCompletionSound}
            />
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle>更新</CardTitle>
          </CardHeader>
          <CardContent className="flex flex-col gap-2.5">
            <div className="flex items-center justify-between gap-4 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] px-3 py-2.5">
              <div className="flex min-w-0 flex-col gap-0.5">
                <span className="text-[13px] font-medium text-[var(--foreground)]">当前版本</span>
                <span className="truncate font-[family-name:var(--font-mono)] text-[12px] text-[var(--muted-foreground)]">
                  v{currentVersion || '未知'}
                </span>
              </div>
              <Button
                variant="secondary"
                size="sm"
                disabled={updateChecking}
                onClick={() => void checkUpdate(false)}
              >
                {updateChecking ? '检查中…' : '检查更新'}
              </Button>
            </div>
            {updateInfo ? (
              <div className="flex items-center justify-between gap-4 rounded-[var(--radius)] border border-[var(--info)]/40 bg-[var(--info)]/5 px-3 py-2.5">
                <div className="flex min-w-0 flex-col gap-0.5">
                  <span className="text-[13px] font-medium text-[var(--foreground)]">
                    发现新版本 v{updateInfo.version}
                  </span>
                  <span className="text-[12px] text-[var(--muted-foreground)]">点击查看更新日志并安装</span>
                </div>
                <Button variant="primary" size="sm" onClick={() => openUpdateDialog()}>
                  查看更新
                </Button>
              </div>
            ) : null}
          </CardContent>
        </Card>
        </div>

        <Card>
          <CardHeader>
            <CardTitle>通用</CardTitle>
          </CardHeader>
          <CardContent className="flex flex-col gap-2.5">
            <SwitchRow
              title="自动检查更新"
              description="启动时与运行期间静默检查新版本；仍可在顶部手动检查"
              checked={autoCheckUpdate}
              onChange={setAutoCheckUpdate}
            />
            <div className="flex items-center justify-between gap-4 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] px-3 py-2.5">
              <div className="flex min-w-0 flex-col gap-0.5">
                <span className="text-[13px] font-medium text-[var(--foreground)]">导航栏</span>
                <span className="text-[12px] text-[var(--muted-foreground)]">调整功能顺序、显隐与启动默认页</span>
              </div>
              <Button variant="secondary" size="sm" onClick={() => setNavOpen(true)}>
                自定义导航栏
              </Button>
            </div>
            <div className="flex items-center justify-between gap-4 rounded-[var(--radius)] border border-[var(--border)] bg-[var(--card)] px-3 py-2.5">
              <div className="flex min-w-0 flex-col gap-0.5">
                <span className="text-[13px] font-medium text-[var(--foreground)]">恢复默认偏好</span>
                <span className="text-[12px] text-[var(--muted-foreground)]">重置本页的日志、通知与更新开关（不影响主题与导航栏）</span>
              </div>
              <Button
                variant="secondary"
                size="sm"
                className="gap-1.5"
                onClick={() => {
                  resetPreferences()
                  notifySuccess('已恢复默认偏好')
                }}
              >
                <RotateCcw className="size-3.5" />
                恢复默认
              </Button>
            </div>
          </CardContent>
        </Card>

        <Card className="lg:col-span-2">
          <CardHeader>
            <CardTitle>数据与清理</CardTitle>
          </CardHeader>
          <CardContent className="flex flex-col gap-3">
            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <label className="flex flex-col gap-1.5 text-[12px]">
                <span className="font-medium text-[var(--foreground)]">历史保留条数</span>
                <Input
                  type="number"
                  min={10}
                  max={1000}
                  value={historyDraft ?? String(historyLimit)}
                  onChange={(event) => setHistoryDraft(event.target.value)}
                />
                <span className="text-[var(--muted-foreground)]">10–1000 条，下一次保存历史时生效</span>
              </label>
              <label className="flex flex-col gap-1.5 text-[12px]">
                <span className="font-medium text-[var(--foreground)]">应用日志保留天数</span>
                <Input
                  type="number"
                  min={1}
                  max={3650}
                  value={logRetentionDraft ?? String(logRetentionDays)}
                  onChange={(event) => setLogRetentionDraft(event.target.value)}
                />
                <span className="text-[var(--muted-foreground)]">超过天数的 app-*.log 会被清理</span>
              </label>
              <label className="flex flex-col gap-1.5 text-[12px]">
                <span className="font-medium text-[var(--foreground)]">构建日志保留数量</span>
                <Input
                  type="number"
                  min={10}
                  max={2000}
                  value={buildLogLimitDraft ?? String(buildLogLimit)}
                  onChange={(event) => setBuildLogLimitDraft(event.target.value)}
                />
                <span className="text-[var(--muted-foreground)]">10–2000 个，超出后清理最旧的构建日志</span>
              </label>
              <label className="flex flex-col gap-1.5 text-[12px]">
                <span className="font-medium text-[var(--foreground)]">旧产物清理阈值（天）</span>
                <Input
                  type="number"
                  min={1}
                  max={3650}
                  value={artifactRetentionDraft ?? String(artifactRetentionDays)}
                  onChange={(event) => setArtifactRetentionDraft(event.target.value)}
                />
                <span className="text-[var(--muted-foreground)]">用于「清理当前项目旧产物」</span>
              </label>
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <Button variant="primary" size="sm" onClick={() => void saveRetentionSettings()}>
                保存清理策略
              </Button>
              <Button
                variant="secondary"
                size="sm"
                disabled={cleanupBusy || !projectRoot}
                title={projectRoot ? projectRoot : '请先选择项目'}
                onClick={() => void cleanupArtifacts()}
              >
                清理当前项目旧产物
              </Button>
              <Button
                variant="secondary"
                size="sm"
                disabled={cleanupBusy}
                onClick={() => void cleanupLogs()}
              >
                立即清理过期日志
              </Button>
            </div>
            <span className="text-[12px] text-[var(--muted-foreground)]">
              旧产物清理仅处理当前项目 target 目录下、超过阈值的 jar/war/zip/ear 等构建产物；日志清理同时作用于应用日志与构建日志。
            </span>
          </CardContent>
        </Card>
      </div>
      <NavigationSettings open={navOpen} onClose={() => setNavOpen(false)} />
    </section>
  )
}
