import {Copy, Crosshair, Loader2, Minimize2} from 'lucide-react'
import {useEffect, useMemo, useState} from 'react'
import {AnimatePresence} from 'motion/react'
import {Button} from '@/components/ui/button'
import {Card, CardContent, CardHeader, CardTitle} from '@/components/ui/card'
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {StatusPill} from '@/components/ui/status-pill'
import {Tabs, TabsContent, TabsList, TabsTrigger} from '@/components/ui/tabs'
import {BuildLogPanel} from '@/components/BuildLogPanel/BuildLogPanel'
import {motion} from '@/lib/motion'
import {useBuildSessionStore} from '@/store/useBuildSessionStore'
import {useBuildProgressStore} from '@/store/useBuildProgressStore'
import {useAppStore} from '@/store/useAppStore'
import {type InspectorTab, useNavigationStore} from '@/store/navigationStore'
import {copyText} from '@/utils/clipboard'
import {describeError, notifyError, notifySuccess} from '@/store/useFeedbackStore'
import {diagnosisCategoryText} from '@/utils/format'
import {buildStatusLabel} from './buildStatusText'
import {useInspectorAvailable} from './inspectorAvailability'

export function InspectorDrawer() {
  const inspectorOpen = useNavigationStore((state) => state.inspectorOpen)
  const inspectorTab = useNavigationStore((state) => state.inspectorTab)
  const setInspectorOpen = useNavigationStore((state) => state.setInspectorOpen)
  const setInspectorTab = useNavigationStore((state) => state.setInspectorTab)
  const buildStatus = useBuildSessionStore((state) => state.status)
  const buildPhase = useBuildSessionStore((state) => state.phase)
  const buildCancelling = useBuildSessionStore((state) => state.cancelling)
  const progressPercent = useBuildProgressStore((state) => state.snapshot.percent)
  const progressIndeterminate = useBuildProgressStore((state) => state.snapshot.indeterminate)
  const diagnosis = useAppStore((state) => state.diagnosis)
  const logs = useAppStore((state) => state.logs)
  const artifacts = useAppStore((state) => state.artifacts)
  const selectedModules = useAppStore((state) => state.selectedModules)
  const focusLogLine = useAppStore((state) => state.focusLogLine)
  const [expanded, setExpanded] = useState(false)

  // 只有构建页或已有构建上下文时才出现，避免在首页/产物页展示无关面板
  const available = useInspectorAvailable()

  // 不再随构建开始/失败强制展开：构建推进时由右下角的 BuildStatusFab
  // 提供状态与入口，是否展开检查器交还给用户决定。

  useEffect(() => {
    if (!inspectorOpen || expanded) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setInspectorOpen(false)
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [expanded, inspectorOpen, setInspectorOpen])

  useEffect(() => {
    if (!available && inspectorOpen) {
      setInspectorOpen(false)
    }
  }, [available, inspectorOpen, setInspectorOpen])

  const logContent = useMemo(
    () => <BuildLogPanel fill onExpand={() => setExpanded(true)} />,
    [],
  )
  // 全屏对话框内不再放「全屏查看」按钮（已在全屏中），用独立实例避免按钮残留
  const fullscreenLogContent = useMemo(() => <BuildLogPanel fill />, [])

  const diagnosisText = useMemo(() => {
    if (!diagnosis) return ''
    return [
      `错误类型：${diagnosisCategoryText[diagnosis.category]}`,
      `摘要：${diagnosis.summary}`,
      '',
      '可能原因：',
      ...diagnosis.possibleCauses.map((item) => `- ${item}`),
      '',
      '建议动作：',
      ...diagnosis.suggestedActions.map((item) => `- ${item}`),
      '',
      '关键日志：',
      ...diagnosis.keywordLines.map((line) => `> ${line}`),
    ].join('\n')
  }, [diagnosis])

  const diagnosisContent = useMemo(() => {
    return (
      <Card>
        <CardHeader className="flex-row items-center justify-between space-y-0">
          <CardTitle>构建诊断</CardTitle>
          <div className="flex items-center gap-1.5">
            <Button
              variant="secondary"
              size="sm"
              className="h-7 gap-1.5"
              disabled={!diagnosis}
              onClick={() => {
                if (!diagnosisText) return
                void (async () => {
                  try {
                    await copyText(diagnosisText)
                    notifySuccess('已复制诊断结果')
                  } catch (error) {
                    notifyError('复制诊断失败', describeError(error))
                  }
                })()
              }}
            >
              <Copy className="size-3.5" />
              复制
            </Button>
            <Button
              variant="secondary"
              size="sm"
              className="h-7 gap-1.5"
              disabled={!diagnosis?.keywordLines.length}
              title="切换到日志页签并定位到首个关键错误行"
              onClick={() => {
                const firstLine = diagnosis?.keywordLines[0]
                if (!firstLine) return
                setInspectorTab('logs')
                focusLogLine(firstLine)
              }}
            >
              <Crosshair className="size-3.5" />
              定位错误
            </Button>
          </div>
        </CardHeader>
        <CardContent>
          {diagnosis ? (
            <div className="flex flex-col gap-2.5">
              <div className="flex flex-wrap items-center gap-2">
                <StatusPill tone="error">{diagnosisCategoryText[diagnosis.category]}</StatusPill>
                <span className="text-[13px] font-medium">{diagnosis.summary}</span>
              </div>
              <div className="text-[13px] font-medium">建议动作</div>
              <ul className="m-0 flex list-none flex-col gap-1 p-0">
                {diagnosis.suggestedActions.map((item) => (
                  <li key={item} className="text-[13px] text-[var(--muted-foreground)]">
                    {item}
                  </li>
                ))}
              </ul>

              {diagnosis.keywordLines.length > 0 ? (
                <>
                  <div className="text-[13px] font-medium">关键日志</div>
                  <ul className="m-0 flex list-none flex-col gap-0.5 p-0">
                    {diagnosis.keywordLines.slice(0, 8).map((line, index) => (
                      <li key={`${index}-${line.slice(0, 24)}`}>
                        <button
                          type="button"
                          className="w-full break-all rounded-[var(--radius)] px-1.5 py-1 text-left font-[family-name:var(--font-mono)] text-[11px] text-[var(--muted-foreground)] transition-colors hover:bg-[var(--accent)] hover:text-[var(--foreground)]"
                          title="点击定位到该日志行"
                          onClick={() => {
                            setInspectorTab('logs')
                            focusLogLine(line)
                          }}
                        >
                          {line}
                        </button>
                      </li>
                    ))}
                  </ul>
                </>
              ) : null}
            </div>
          ) : (
            <div className="flex min-h-24 items-center justify-center text-[13px] text-[var(--muted-foreground)]">
              构建失败后自动生成诊断
            </div>
          )}
        </CardContent>
      </Card>
    )
  }, [diagnosis, diagnosisText, focusLogLine, setInspectorTab])

  const detailsContent = useMemo(() => {
    return (
      <Card>
        <CardHeader>
          <CardTitle>构建上下文</CardTitle>
        </CardHeader>
        <CardContent>
          <dl className="m-0 grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-[13px]">
            <dt className="text-[var(--muted-foreground)]">构建状态</dt>
            <dd className="m-0">{buildStatus}</dd>
            <dt className="text-[var(--muted-foreground)]">日志行数</dt>
            <dd className="m-0">{logs.length}</dd>
            <dt className="text-[var(--muted-foreground)]">选中模块</dt>
            <dd className="m-0">{selectedModules.length || '全部项目'}</dd>
            <dt className="text-[var(--muted-foreground)]">当前产物</dt>
            <dd className="m-0">{artifacts.length}</dd>
          </dl>
        </CardContent>
      </Card>
    )
  }, [buildStatus, logs.length, selectedModules.length, artifacts.length])

  if (!available) return null

  return (
    <>
      <AnimatePresence>
        {inspectorOpen ? (
          <motion.div
            key="inspector-overlay"
            className="absolute inset-0 z-20 bg-black/20 lg:hidden"
            initial={{opacity: 0}}
            animate={{opacity: 1}}
            exit={{opacity: 0}}
            transition={{duration: 0.15, ease: [0.2, 0, 0, 1]}}
            onClick={() => setInspectorOpen(false)}
            aria-hidden
          />
        ) : null}
      </AnimatePresence>
      <AnimatePresence>
        {inspectorOpen ? (
          <motion.aside
            key="inspector-drawer"
            className="absolute bottom-4 right-4 top-4 z-30 flex w-[min(480px,calc(100vw-2rem))] flex-col overflow-hidden rounded-2xl border border-[var(--border)] bg-[var(--card)] shadow-2xl"
            // 从右侧滑入 + 淡入：纯位移不缩放，内容全程无拉伸变形，观感自然
            initial={{opacity: 0, x: 48, scale: 0.98}}
            animate={{opacity: 1, x: 0, scale: 1}}
            exit={{opacity: 0, x: 48, scale: 0.98}}
            transition={{type: 'spring', stiffness: 380, damping: 36}}
          >
            <div className="flex h-11 shrink-0 items-center justify-between border-b border-[var(--border)] pl-4 pr-2">
              <div className="flex min-w-0 items-center gap-2">
                <span className="text-[13px] font-semibold">检查器</span>
                {buildPhase === 'starting' || buildPhase === 'running' ? (
                  <span className="flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--muted)] px-2 py-0.5 text-[11px] font-medium">
                    <Loader2 className="size-3 shrink-0 animate-spin text-[var(--primary)]" />
                    {buildStatusLabel(buildCancelling, progressIndeterminate, progressPercent)}
                  </span>
                ) : null}
              </div>
              <div className="flex items-center gap-0.5">
                <Button
                  variant="ghost"
                  size="iconSm"
                  aria-label="收起检查器"
                  onClick={() => setInspectorOpen(false)}
                >
                  <Minimize2 />
                </Button>
              </div>
            </div>
            <Tabs
              value={inspectorTab}
              onValueChange={(key) => setInspectorTab(key as InspectorTab)}
              className="flex min-h-0 flex-1 flex-col"
            >
              <TabsList className="mx-4 mt-2 h-8 shrink-0 rounded-none border-b border-[var(--border)] bg-transparent p-0">
                <TabsTrigger value="logs" className="rounded-none border-b-2 border-transparent px-3 data-[state=active]:border-[var(--primary)] data-[state=active]:bg-transparent">
                  日志
                </TabsTrigger>
                <TabsTrigger value="diagnosis" className="rounded-none border-b-2 border-transparent px-3 data-[state=active]:border-[var(--primary)] data-[state=active]:bg-transparent">
                  构建诊断
                </TabsTrigger>
                <TabsTrigger value="details" className="rounded-none border-b-2 border-transparent px-3 data-[state=active]:border-[var(--primary)] data-[state=active]:bg-transparent">
                  构建详情
                </TabsTrigger>
              </TabsList>
              <TabsContent value="logs" className="mt-0 flex min-h-0 flex-1 flex-col overflow-hidden p-3">
                <div className="min-h-0 flex-1">{logContent}</div>
              </TabsContent>
              <TabsContent value="diagnosis" className="mt-0 min-h-0 flex-1 overflow-y-auto p-4">
                {diagnosisContent}
              </TabsContent>
              <TabsContent value="details" className="mt-0 min-h-0 flex-1 overflow-y-auto p-4">
                {detailsContent}
              </TabsContent>
            </Tabs>
          </motion.aside>
        ) : null}
      </AnimatePresence>
      <Dialog open={expanded} onOpenChange={setExpanded}>
        <DialogContent className="flex h-[85vh] max-w-[90vw] flex-col p-0">
          <DialogHeader className="border-b border-[var(--border)] px-5 py-3">
            <DialogTitle>检查器</DialogTitle>
          </DialogHeader>
          <div className="min-h-0 flex-1 overflow-hidden p-4">{fullscreenLogContent}</div>
        </DialogContent>
      </Dialog>
    </>
  )
}
