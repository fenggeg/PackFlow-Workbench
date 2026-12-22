import {create} from 'zustand'
import {api, createDefaultBuildOptions, isTauriRuntime, selectProjectDirectory} from '../services/tauri-api'
import {diagnoseBuildFailure} from '../services/buildDiagnosisService'
import {appendBoundedItems} from '../utils/boundedBuffer'
import {normalizeBuildOptions} from '../utils/buildOptions'
import {getErrorMessage} from '../utils/errors'
import {extractFailedModules} from '../utils/failedModules'
import {notifyError, notifySuccess} from './useFeedbackStore'
import {useBuildProgressStore} from './useBuildProgressStore'
import {useBuildSessionStore} from './useBuildSessionStore'
import {useDependencyStore} from './useDependencyStore'
import {useEnvironmentStore} from './useEnvironmentStore'
import {useGitStore} from './useGitStore'
import {usePreferencesStore} from './usePreferencesStore'
import type {
    BuildArtifact,
    BuildDiagnosis,
    BuildEnvironment,
    BuildFinishedEvent,
    BuildHistoryRecord,
    BuildLogEvent,
    BuildOptions,
    BuildStatus,
    BuildTemplate,
    GitBuildSnapshot,
    MavenModule,
    MavenProject,
    PersistedBuildStatus,
    PreflightResult,
} from '../types/domain'

const flattenModules = (modules: MavenModule[]): MavenModule[] =>
  modules.flatMap((moduleItem) => [moduleItem, ...flattenModules(moduleItem.children ?? [])])

interface AppState {
  project?: MavenProject
  selectedModule?: MavenModule
  selectedModules: MavenModule[]
  selectedModuleIds: string[]
  buildOptions: BuildOptions
  /** 日志定位请求：token 保证同一行可重复触发 */
  logFocusRequest?: {line: string; token: number}
  logs: BuildLogEvent[]
  diagnosis?: BuildDiagnosis
  /** 最近一次失败构建解析出的失败模块相对路径 */
  failedModules: string[]
  artifacts: BuildArtifact[]
  history: BuildHistoryRecord[]
  templates: BuildTemplate[]
  loading: boolean
  error?: string
  initialized: boolean
  initialize: () => Promise<void>
  chooseProject: () => Promise<void>
  parseProjectPath: (rootPath: string) => Promise<void>
  setSelectedModules: (moduleIds: string[]) => void
  selectAllProject: () => void
  setBuildOption: <K extends keyof BuildOptions>(
    key: K,
    value: BuildOptions[K],
  ) => void
  /** 用户手工写入命令（会锁定命令，自动生成结果不再覆盖） */
  setEditableCommand: (command: string) => void
  /** 解除命令锁定并按当前参数重新生成；返回是否生成成功 */
  resetEditableCommand: () => Promise<boolean>
  /** 让日志区滚动定位到包含该文本的日志行（诊断结果「定位错误」用） */
  focusLogLine: (line: string) => void
  /** 高频改动（逐字输入）走防抖，避免每次按键都发一次 IPC */
  scheduleCommandPreview: () => void
  /** 立即冲刷待执行的预览请求，开始构建前必须调用 */
  flushCommandPreview: () => Promise<void>
  /** 返回是否成功得到命令预览（失败时已内部提示） */
  refreshCommandPreview: () => Promise<boolean>
  setGoals: (goals: string[]) => void
  setCommonArgs: (args: string[]) => void
  setExtraArgs: (args: string[]) => void
  setThreadCount: (threadCount?: number) => void
  clearError: () => void
  reloadProjectModules: (rootPath: string) => Promise<void>
  /** 构建前检查结果（最近一次） */
  preflight?: PreflightResult
  runPreflight: () => Promise<PreflightResult | undefined>
  /** 返回是否真正发起了构建（预检未通过 / 被拦截 / 启动失败均为 false） */
  startBuild: () => Promise<boolean>
  /** 仅重试失败模块（解除命令锁并按失败模块范围重新生成命令） */
  retryFailedModules: (modulePaths?: string[]) => Promise<boolean>
  /** 从历史记录重试失败模块（必要时先切换项目） */
  retryFailedModulesFromHistory: (record: BuildHistoryRecord) => Promise<boolean>
  cancelBuild: () => Promise<void>
  appendBuildLog: (event: BuildLogEvent) => void
  clearBuildLogs: () => void
  finishBuild: (event: BuildFinishedEvent) => void
  loadHistoryAndTemplates: () => Promise<void>
  /** 返回是否删除成功（失败时已内部提示） */
  deleteHistory: (historyId: string) => Promise<boolean>
  /** 载入历史参数；属于其他项目时会先切换项目。返回是否载入成功 */
  rerunHistory: (record: BuildHistoryRecord) => Promise<boolean>
  rerunHistoryNow: (record: BuildHistoryRecord) => Promise<boolean>
  /** 以下写操作统一返回是否成功（失败时已内部提示） */
  saveTemplate: (name: string) => Promise<boolean>
  updateTemplate: (template: BuildTemplate) => Promise<boolean>
  applyTemplate: (template: BuildTemplate) => void
  deleteTemplate: (templateId: string) => Promise<boolean>
  /** 返回是否删除成功（失败时已内部提示） */
  removeArtifact: (path: string, recordOnly?: boolean, projectRoot?: string) => Promise<boolean>
}

const envStore = () => useEnvironmentStore.getState()

/**
 * 错误统一出口：写入 store 的同时弹出通知。
 * 之前只有 ProjectSelector 消费 error，导致绝大多数失败对用户完全不可见。
 */
const fail = (message: string) => {
  useAppStore.setState({error: message})
  notifyError(message)
}

const moduleSelectionLabel = (modules: MavenModule[], modulePath: string) => {
  if (!modulePath) {
    return '全部项目'
  }
  if (modules.length === 1) {
    return modules[0].artifactId
  }
  return `${modules.length} 个模块`
}

const findModulesByPaths = (modules: MavenModule[], modulePath: string) => {
  const paths = modulePath
    .split(',')
    .map((item) => item.trim())
    .filter(Boolean)
  const allModules = flattenModules(modules)
  return paths
    .map((path) => allModules.find((moduleItem) => moduleItem.relativePath === path))
    .filter((moduleItem): moduleItem is MavenModule => Boolean(moduleItem))
}

const toHistoryStatus = (status: PersistedBuildStatus): BuildStatus => status

// 日志批量缓冲：高频 Maven 输出按 ~50ms 合并写入，降低 re-render 压力
const pendingLogBuffer: BuildLogEvent[] = []
let logFlushTimer: ReturnType<typeof setTimeout> | null = null
/** 日志事件单调序号：供日志列表作为稳定 key，窗口滑动时不整体重挂载 */
let logEventSeq = 0

const withLogId = (event: BuildLogEvent): BuildLogEvent => ({
  ...event,
  id: ++logEventSeq,
})

const flushPendingLogs = () => {
  logFlushTimer = null
  if (pendingLogBuffer.length === 0) return
  const batch = pendingLogBuffer.splice(0, pendingLogBuffer.length)
  useAppStore.setState((state) => ({
    logs: appendBoundedItems(state.logs, batch, 5000),
  }))
  // 进度与日志同源：整批一次性推导，避免每行都触发一次状态更新
  useBuildProgressStore.getState().ingestLines(batch.map((event) => event.line))
}

const scheduleLogFlush = (event: BuildLogEvent) => {
  const last = pendingLogBuffer.at(-1)
  if (isSameBuildLogLine(last, event)) {
    return
  }
  pendingLogBuffer.push(withLogId(event))
  if (!logFlushTimer) {
    logFlushTimer = setTimeout(flushPendingLogs, 50)
  }
}

const appendSystemLog = (
  logs: BuildLogEvent[],
  buildId: string | undefined,
  line: string,
): BuildLogEvent[] => appendBoundedItems(logs, [withLogId({
  buildId: buildId ?? 'pending',
  stream: 'system',
  line,
})], 5000)

const isSameBuildLogLine = (
  previous: BuildLogEvent | undefined,
  next: BuildLogEvent,
) =>
  Boolean(previous)
  && previous?.buildId === next.buildId
  && previous.stream === next.stream
  && previous.line === next.line

const sortTemplates = (templates: BuildTemplate[]) =>
  [...templates].sort((left, right) => {
    if (Boolean(left.pinned) !== Boolean(right.pinned)) {
      return left.pinned ? -1 : 1
    }
    return (right.updatedAt ?? '').localeCompare(left.updatedAt ?? '')
      || left.name.localeCompare(right.name, 'zh-CN')
  })

const notifyBuildFinished = (status: PersistedBuildStatus, durationMs: number, artifactCount: number) => {
  const success = status === 'SUCCESS'
  const title = success ? 'Maven 打包完成' : status === 'CANCELLED' ? 'Maven 打包已停止' : 'Maven 打包失败'
  const seconds = Math.max(1, Math.round(durationMs / 1000))
  const body = success
    ? `耗时 ${seconds}s，发现 ${artifactCount} 个产物。`
    : `耗时 ${seconds}s，请查看构建日志。`
  // 通知与提示音的开关在设置页，默认都开启
  const {desktopNotification, completionSound} = usePreferencesStore.getState()

  if (desktopNotification) {
    try {
      if ('Notification' in window) {
        if (Notification.permission === 'granted') {
          new Notification(title, { body })
        } else if (Notification.permission === 'default') {
          void Notification.requestPermission().then((permission) => {
            if (permission === 'granted') {
              new Notification(title, { body })
            }
          })
        }
      }
    } catch {
      // Desktop notification unavailable.
    }
  }

  if (completionSound) {
    try {
      const AudioContextClass = window.AudioContext
        ?? (window as typeof window & { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
      if (!AudioContextClass) {
        return
      }
      const context = new AudioContextClass()
      const oscillator = context.createOscillator()
      const gain = context.createGain()
      oscillator.type = success ? 'sine' : 'triangle'
      oscillator.frequency.value = success ? 880 : 220
      gain.gain.setValueAtTime(0.0001, context.currentTime)
      gain.gain.exponentialRampToValueAtTime(0.08, context.currentTime + 0.02)
      gain.gain.exponentialRampToValueAtTime(0.0001, context.currentTime + 0.22)
      oscillator.connect(gain)
      gain.connect(context.destination)
      oscillator.start()
      oscillator.stop(context.currentTime + 0.24)
      oscillator.onended = () => void context.close()
    } catch {
      // User system blocks audio.
    }
  }
}

// 命令预览请求序号，防止慢响应覆盖新命令
let previewRequestId = 0
let previewTimer: ReturnType<typeof setTimeout> | null = null
let logFocusTokenSeq = 0
// 项目解析请求序号：快速连续切换项目时，先发后到的解析结果必须被丢弃
let projectRequestSeq = 0

/**
 * 启动时固化的构建快照：历史记录必须描述「实际执行的构建」，
 * 而不是构建结束时界面上可能已被修改的当前参数。
 */
interface LaunchSnapshot {
  buildOptions: BuildOptions
  selectedModules: MavenModule[]
  environment: BuildEnvironment
  gitSnapshot?: GitBuildSnapshot
}
let launchSnapshot: LaunchSnapshot | null = null

const clearPreviewTimer = () => {
  if (previewTimer) {
    clearTimeout(previewTimer)
    previewTimer = null
  }
}

/** 初始化幂等标志：React StrictMode 下 effect 会执行两次 */
let initializeStarted = false

export const useAppStore = create<AppState>((set, get) => ({
  buildOptions: createDefaultBuildOptions(),
  logs: [],
  diagnosis: undefined,
  failedModules: [],
  artifacts: [],
  history: [],
  templates: [],
  selectedModules: [],
  selectedModuleIds: [],
  loading: false,
  initialized: false,

  initialize: async () => {
    // StrictMode / 多次挂载下只初始化一次，避免重复加载历史与解析项目
    if (initializeStarted) return
    initializeStarted = true
    try {
      await get().loadHistoryAndTemplates()
      await envStore().loadSettings()
      const settings = envStore().environmentSettings
      if (settings?.lastProjectPath) {
        await get().parseProjectPath(settings.lastProjectPath)
      } else {
        await envStore().detectForProject('')
      }
    } catch (error) {
      // 非首次启动时，记录错误让用户感知；首次启动或浏览器预览则保持空白工作台
      if (isTauriRuntime()) {
        fail(getErrorMessage(error))
      }
    } finally {
      set({initialized: true})
    }
  },

  chooseProject: async () => {
    try {
      const rootPath = await selectProjectDirectory()
      if (rootPath) {
        await get().parseProjectPath(rootPath)
      }
    } catch (error) {
      fail(getErrorMessage(error))
    }
  },

  parseProjectPath: async (rootPath: string) => {
    const session = useBuildSessionStore.getState()
    // 会话忙（starting/running/finalizing）时禁止切换项目：starting 窗口里
    // 切换会留下一个没人跟踪的孤儿构建
    if (session.isBusy()) {
      fail('构建进行中，请先停止当前构建再切换项目。')
      return
    }
    const requestId = ++projectRequestSeq
    // 会话状态随项目切换整体作废
    session.reset()
    set({
      loading: true,
      error: undefined,
      project: undefined,
      selectedModule: undefined,
      selectedModules: [],
      selectedModuleIds: [],
      logs: [],
      diagnosis: undefined,
      failedModules: [],
      artifacts: [],
      preflight: undefined,
    })
    pendingLogBuffer.length = 0
    if (logFlushTimer) {
      clearTimeout(logFlushTimer)
      logFlushTimer = null
    }
    clearPreviewTimer()
    useBuildProgressStore.getState().reset()
    useGitStore.getState().resetForProject()
    // 冲突结果属于上一个项目，必须清空，否则会展示错误项目的扫描结果
    useDependencyStore.getState().clear()
    try {
      const [project] = await Promise.all([
        api.parseMavenProject(rootPath),
        envStore().detectForProject(rootPath),
      ])
      // 过期请求：已有更新的项目切换发起，丢弃本次结果
      if (requestId !== projectRequestSeq) return
      // 注意：不要把「项目绑定的方案」回写为全局 activeProfileId。
      // 后端 detect_environment 已经按「项目绑定优先、其次全局」解析，
      // 若在这里把绑定结果提升为全局值，下一个未绑定的项目会错误地继承上一个项目的方案。
      const buildOptions = normalizeBuildOptions(createDefaultBuildOptions(project.rootPath, ''))
      set({
        project,
        selectedModule: undefined,
        selectedModules: [],
        selectedModuleIds: [],
        buildOptions,
      })
      await envStore().saveLastProjectPath(project.rootPath)
      if (requestId !== projectRequestSeq) return
      await get().refreshCommandPreview()
      if (requestId !== projectRequestSeq) return
      void useGitStore.getState().checkGitStatus(project.rootPath)
    } catch (error) {
      if (requestId === projectRequestSeq) {
        fail(getErrorMessage(error))
      }
    } finally {
      if (requestId === projectRequestSeq) {
        set({loading: false})
      }
    }
  },

  setSelectedModules: (moduleIds: string[]) => {
    const project = get().project
    if (!project) {
      return
    }
    const allModules = flattenModules(project.modules)
    const selectedModules = moduleIds
      .map((moduleId) => allModules.find((moduleItem) => moduleItem.id === moduleId))
      .filter((moduleItem): moduleItem is MavenModule => Boolean(moduleItem))
    // 根聚合模块的 relativePath 为空串，直接 join 会产出 "-pl ,sub" 这类非法参数
    const selectedModulePath = selectedModules
      .map((moduleItem) => moduleItem.relativePath.trim())
      .filter(Boolean)
      .join(',')

    set((state) => ({
      selectedModule: selectedModules[0],
      selectedModules,
      selectedModuleIds: selectedModules.map((moduleItem) => moduleItem.id),
      buildOptions: {
        ...state.buildOptions,
        selectedModulePath,
      },
      preflight: undefined,
    }))
    void get().refreshCommandPreview()
  },

  clearError: () => set({error: undefined}),

  /**
   * 仅刷新项目模块信息（Git 拉取 / 切分支后使用）。
   * 旧实现调用 parseProjectPath，会连带清空日志、产物、诊断与已选模块。
   */
  reloadProjectModules: async (rootPath: string) => {
    const requestId = projectRequestSeq
    try {
      const project = await api.parseMavenProject(rootPath)
      // 加载期间发生了项目切换（或当前项目已不属于该路径）：丢弃旧项目结果
      if (requestId !== projectRequestSeq || get().project?.rootPath !== rootPath) {
        return
      }
      const previousPaths = get().selectedModules.map((moduleItem) => moduleItem.relativePath)
      const allModules = flattenModules(project.modules)
      const selectedModules = previousPaths
        .map((path) => allModules.find((moduleItem) => moduleItem.relativePath === path))
        .filter((moduleItem): moduleItem is MavenModule => Boolean(moduleItem))

      set((state) => ({
        project,
        selectedModule: selectedModules[0],
        selectedModules,
        selectedModuleIds: selectedModules.map((moduleItem) => moduleItem.id),
        buildOptions: {
          ...state.buildOptions,
          selectedModulePath: selectedModules.map((moduleItem) => moduleItem.relativePath).join(','),
        },
      }))
      await get().refreshCommandPreview()
    } catch (error) {
      if (requestId === projectRequestSeq) {
        fail(getErrorMessage(error))
      }
    }
  },

  selectAllProject: () => {
    set((state) => ({
      selectedModule: undefined,
      selectedModules: [],
      selectedModuleIds: [],
      buildOptions: {
        ...state.buildOptions,
        selectedModulePath: '',
      },
      preflight: undefined,
    }))
    void get().refreshCommandPreview()
  },

  setBuildOption: (key, value) => {
    set((state) => ({
      buildOptions: normalizeBuildOptions({
        ...state.buildOptions,
        [key]: value,
      }),
    }))
    get().scheduleCommandPreview()
  },

  setGoals: (goals) => {
    set((state) => ({
      buildOptions: normalizeBuildOptions({...state.buildOptions, goals}),
    }))
    get().scheduleCommandPreview()
  },

  setCommonArgs: (commonArgs) => {
    set((state) => ({
      buildOptions: normalizeBuildOptions({...state.buildOptions, commonArgs}),
    }))
    get().scheduleCommandPreview()
  },

  setExtraArgs: (extraArgs) => {
    set((state) => ({
      buildOptions: normalizeBuildOptions({...state.buildOptions, extraArgs}),
    }))
    get().scheduleCommandPreview()
  },

  setThreadCount: (threadCount) => {
    set((state) => ({
      buildOptions: normalizeBuildOptions({...state.buildOptions, threadCount}),
    }))
    get().scheduleCommandPreview()
  },

  setEditableCommand: (command: string) => {
    set((state) => ({
      buildOptions: {
        ...state.buildOptions,
        editableCommand: command,
        // 用户显式写入即锁定，后续自动生成不再覆盖
        commandLocked: true,
      },
    }))
  },

  focusLogLine: (line) => {
    const trimmed = line.trim()
    if (!trimmed) return
    // 自增序号而非时间戳：同一毫秒内连续两次定位也能区分开
    set({logFocusRequest: {line: trimmed, token: ++logFocusTokenSeq}})
  },

  resetEditableCommand: async () => {
    set((state) => ({
      buildOptions: {
        ...state.buildOptions,
        commandLocked: false,
      },
    }))
    return get().refreshCommandPreview()
  },

  scheduleCommandPreview: () => {
    clearPreviewTimer()
    previewTimer = setTimeout(() => {
      previewTimer = null
      void get().refreshCommandPreview()
    }, 200)
  },

  flushCommandPreview: async () => {
    clearPreviewTimer()
    await get().refreshCommandPreview()
  },

  refreshCommandPreview: async () => {
    // 环境状态唯一来源是 useEnvironmentStore；useAppStore 不再持有镜像
    const environment = envStore().environment
    // 发送前先归一化，保证 goals 顺序与 customArgs 合成结果一致
    const buildOptions = normalizeBuildOptions(get().buildOptions)
    set({buildOptions})
    if (!environment || !buildOptions.projectRoot) {
      return false
    }

    const requestId = ++previewRequestId
    try {
      const editableCommand = await api.buildCommandPreview({
        options: buildOptions,
        environment,
      })
      // 仅应用最新一次请求的结果
      if (requestId !== previewRequestId) {
        return false
      }
      // 用户已手工锁定命令时不再回写，否则「完整命令预览」里的改动会被自动生成覆盖
      set((state) => ({
        buildOptions: state.buildOptions.commandLocked
          ? state.buildOptions
          : {
              ...state.buildOptions,
              editableCommand,
            },
      }))
      return true
    } catch (error) {
      if (requestId !== previewRequestId) {
        return false
      }
      fail(getErrorMessage(error))
      return false
    }
  },

  runPreflight: async () => {
    const { buildOptions } = get()
    const environment = envStore().environment
    if (!buildOptions.projectRoot) {
      fail('请先选择项目。')
      return undefined
    }
    try {
      const preflight = await api.preflightBuild({
        projectRoot: buildOptions.projectRoot,
        modulePath: buildOptions.selectedModulePath,
        javaHome: environment?.javaHome,
        mavenHome: environment?.mavenHome,
        mavenPath: environment?.mavenPath,
        useMavenWrapper: environment?.useMavenWrapper ?? false,
        settingsXmlPath: environment?.settingsXmlPath,
        localRepoPath: environment?.localRepoPath,
      })
      set({preflight})
      return preflight
    } catch (error) {
      fail(getErrorMessage(error))
      return undefined
    }
  },

  startBuild: async () => {
    const { buildOptions } = get()
    const environment = envStore().environment
    const session = useBuildSessionStore.getState()
    // beginStart 是同步原子迁移：占住启动权后，双击/重复触发都会在这里被挡下
    const previousPhase = session.phase
    if (!session.beginStart()) {
      if (previousPhase === 'running') {
        fail('已有构建正在运行，请先停止后再开始。')
      }
      return false
    }
    if (!environment || !buildOptions.projectRoot || !buildOptions.editableCommand.trim()) {
      session.abortStart()
      fail('请先选择项目并确认构建命令。')
      return false
    }

    try {
      // 先冲刷防抖中的预览请求，确保用的是最新参数生成的命令
      await get().flushCommandPreview()
      const command = get().buildOptions.editableCommand.trim()
      if (!command) {
        session.abortStart()
        fail('请先选择项目并确认构建命令。')
        return false
      }

      // 构建前预检：明显会失败的配置直接拦住，避免白等一轮 Maven 启动
      const preflight = await get().runPreflight()
      if (!preflight) {
        // 预检本身调用失败（IPC 异常等）：不能当成通过继续启动构建
        session.abortStart()
        return false
      }
      if (!preflight.ok) {
        session.abortStart()
        const failed = preflight.checks.filter((check) => check.status === 'fail')
        fail(`构建前检查未通过：${failed.map((check) => check.message).join(' ')}`)
        return false
      }

      // 预检期间用户可能改过参数/环境：以此刻的状态固化启动快照，确保
      // API 入参与最终写入历史的记录一致，且都是本次真正启动的内容
      const launchBuildOptions = get().buildOptions
      const launchModules = get().selectedModules
      const launchEnvironment = envStore().environment
      const launchCommand = launchBuildOptions.editableCommand.trim()
      if (!launchEnvironment || !launchCommand) {
        session.abortStart()
        fail('请先选择项目并确认构建命令。')
        return false
      }
      // Git 信息只是附加上下文，命令执行失败不影响构建本身
      let gitSnapshot: GitBuildSnapshot | undefined
      try {
        gitSnapshot = await api.getGitBuildSnapshot(launchBuildOptions.projectRoot)
      } catch {
        gitSnapshot = undefined
      }
      launchSnapshot = {
        buildOptions: { ...launchBuildOptions },
        selectedModules: [...launchModules],
        environment: { ...launchEnvironment },
        gitSnapshot,
      }

      // 同步提交 RUNNING：UI 立即进入构建态；此后只剩发起 IPC 一段异步窗口
      session.markLaunched(Date.now())
      set({
        logs: [],
        diagnosis: undefined,
        failedModules: [],
        artifacts: [],
        error: undefined,
      })
      useBuildProgressStore.getState().startRun({
        totalModules: launchModules.length > 0 ? launchModules.length : 1,
        goals: launchBuildOptions.goals,
        skipTests: launchBuildOptions.skipTests,
      })

      try {
        const currentBuildId = await api.startBuild({
          projectRoot: launchBuildOptions.projectRoot,
          command: launchCommand,
          modulePath: launchBuildOptions.selectedModulePath,
          moduleArtifactId: moduleSelectionLabel(launchModules, launchBuildOptions.selectedModulePath),
          javaHome: launchEnvironment.javaHome,
          mavenHome: launchEnvironment.mavenHome,
          useMavenWrapper: launchEnvironment.useMavenWrapper,
        })
        session.markRunning(currentBuildId, crypto.randomUUID())
        if (useBuildSessionStore.getState().cancelling) {
          set((state) => ({
            logs: appendSystemLog(state.logs, currentBuildId, '构建进程已启动，继续发送停止请求。'),
          }))
          try {
            await api.cancelBuild(currentBuildId)
          } catch (cancelError) {
            const message = getErrorMessage(cancelError)
            set((state) => ({
              logs: appendSystemLog(state.logs, currentBuildId, `停止请求发送失败：${message}`),
            }))
            throw cancelError
          }
        }
        return true
      } catch (error) {
        const message = getErrorMessage(error)
        launchSnapshot = null
        session.failStart()
        set((state) => ({
          error: message,
          logs: appendSystemLog(state.logs, useBuildSessionStore.getState().buildId, `构建启动或停止请求失败：${message}`),
        }))
        // 同步失败给进度面板：否则 startRun 启动的 tick 会一直空转，面板永远停在"构建中"
        useBuildProgressStore.getState().fail(message)
        notifyError('构建启动失败', message)
        return false
      }
    } finally {
      // 防御性兜底：任何停在 starting 的会话必须回滚，否则并发名额/守卫会被卡死
      const leftover = useBuildSessionStore.getState()
      if (leftover.phase === 'starting') {
        leftover.abortStart()
      }
    }
  },

  cancelBuild: async () => {
    const session = useBuildSessionStore.getState()
    // 会话未在推进时拒绝（按钮本应隐藏，这里是状态机层面的保险）
    if (!session.requestCancel()) {
      return
    }
    useBuildProgressStore.getState().markCancelling()
    const currentBuildId = session.buildId
    if (!currentBuildId) {
      set((state) => ({
        logs: appendSystemLog(state.logs, undefined, '已请求停止，等待构建进程初始化完成。'),
      }))
      return
    }
    set((state) => ({
      logs: appendSystemLog(state.logs, currentBuildId, '已请求停止构建。'),
    }))
    try {
      set((state) => ({
        logs: appendSystemLog(state.logs, currentBuildId, `正在调用后端停止命令：cancel_build(${currentBuildId})`),
      }))
      await api.cancelBuild(currentBuildId)
      set((state) => ({
        logs: appendSystemLog(state.logs, currentBuildId, '后端停止命令已返回，等待构建进程退出。'),
      }))
    } catch (error) {
      const message = getErrorMessage(error)
      session.cancelFailed()
      set((state) => ({
        error: message,
        logs: appendSystemLog(state.logs, currentBuildId, `停止请求发送失败：${message}`),
      }))
      notifyError('停止构建失败', message)
    }
  },

  appendBuildLog: (event: BuildLogEvent) => {
    const {phase, buildId} = useBuildSessionStore.getState()
    if (phase === 'starting' || phase === 'running') {
      // 启动瞬间 buildId 可能尚未写入，此时接受全部日志
      if (buildId && event.buildId !== buildId) {
        return
      }
    } else if (!buildId || event.buildId !== buildId) {
      // 构建已结束或未开始时，丢弃迟到的进程输出
      return
    }
    scheduleLogFlush(event)
  },

  clearBuildLogs: () => {
    pendingLogBuffer.length = 0
    if (logFlushTimer) {
      clearTimeout(logFlushTimer)
      logFlushTimer = null
    }
    set({ logs: [], diagnosis: undefined, failedModules: [] })
    useBuildProgressStore.getState().reset()
  },

  finishBuild: (event: BuildFinishedEvent) => {
    const session = useBuildSessionStore.getState()
    // 允许两种情况：id 已知且匹配；或启动竞态中（starting）id 尚未写入
    const acceptById = session.buildId !== undefined && event.buildId === session.buildId
    const acceptPending = session.phase === 'starting' && session.buildId === undefined
    if (!acceptById && !acceptPending) {
      return
    }
    // running|starting → finalizing；返回 false 说明会话已在收尾（重复事件），丢弃
    if (!session.beginFinalize()) {
      return
    }
    // 先冲刷缓冲日志，再读取最新 logs，确保诊断拿到完整输出
    flushPendingLogs()
    // 历史记录使用启动时固化的快照，避免运行期间修改参数/环境导致记录与实际执行不一致
    const snapshot = launchSnapshot
    const { logs } = get()
    const currentProject = get().project
    const buildOptions = snapshot?.buildOptions ?? get().buildOptions
    const selectedModules = snapshot?.selectedModules ?? get().selectedModules
    const environment = snapshot?.environment ?? envStore().environment
    const startedAt = session.startedAt
    const diagnosis = event.status === 'FAILED'
      ? diagnoseBuildFailure(event.buildId, logs, environment)
      : undefined
    const failedModules = event.status === 'FAILED'
      ? extractFailedModules(
          logs,
          currentProject?.modules ?? [],
          currentProject?.artifactId,
        )
      : []
    const record: BuildHistoryRecord = {
      id: event.buildId,
      createdAt: new Date(startedAt ?? Date.now()).toISOString(),
      projectRoot: buildOptions.projectRoot,
      modulePath: buildOptions.selectedModulePath,
      moduleArtifactId: moduleSelectionLabel(selectedModules, buildOptions.selectedModulePath),
      command: buildOptions.editableCommand,
      status: event.status,
      durationMs: event.durationMs,
      javaHome: environment?.javaHome,
      mavenHome: environment?.mavenHome,
      useMavenWrapper: environment?.useMavenWrapper ?? false,
      buildOptions: { ...buildOptions },
      artifacts: [],
      // 记录日志文件位置，之后可在历史里回看完整日志
      logPath: event.logPath,
      gitBranch: snapshot?.gitSnapshot?.branch,
      gitCommitHash: snapshot?.gitSnapshot?.commitHash,
      gitCommitShortHash: snapshot?.gitSnapshot?.shortHash,
      gitCommitSubject: snapshot?.gitSnapshot?.subject,
      failedModules,
      diagnosis,
    }
    launchSnapshot = null
    // 同步进度状态：失败/取消立即标记，成功则进入产物扫描阶段
    if (event.status === 'FAILED') {
      useBuildProgressStore.getState().fail(diagnosis?.summary)
    } else if (event.status === 'CANCELLED') {
      useBuildProgressStore.getState().cancelComplete()
    } else {
      useBuildProgressStore.getState().startArtifactScan()
    }

    void (async () => {
      try {
        const artifacts = event.status === 'SUCCESS'
          ? await api
              .scanBuildArtifacts(record.projectRoot, record.modulePath, startedAt)
              .catch(() => [])
          : []
        // 仅在仍是同一次构建时回填，避免覆盖新一轮构建状态。
        // 无 token 的兜底分支必须校验项目/模块未变化：构建队列切换项目后
        // parseProjectPath 会清空 artifacts，迟到的扫描结果不能把旧项目产物带回来。
        const currentSession = useBuildSessionStore.getState()
        const stillSameRun = currentSession.runToken === session.runToken
          || (!currentSession.runToken
            && currentSession.buildId === undefined
            && !currentSession.isBusy()
            && get().buildOptions.projectRoot === record.projectRoot
            && get().buildOptions.selectedModulePath === record.modulePath)
        if (stillSameRun && !useBuildSessionStore.getState().isBusy()) {
          set({ artifacts })
        }
        if (event.status === 'SUCCESS') {
          useBuildProgressStore.getState().complete()
        }
        notifyBuildFinished(event.status, event.durationMs, artifacts.length)
        await api.saveBuildHistory({ ...record, artifacts: stillSameRun ? artifacts : [] })
        await get().loadHistoryAndTemplates()
      } catch (error) {
        console.error('Failed to save build history:', error)
      }
    })()
    set({ diagnosis, failedModules })
    // finalizing → done：写入最终状态与耗时，清空会话身份。
    // 队列 store 订阅 status 离开 RUNNING 的迁移来调度下一项。
    session.finish(toHistoryStatus(event.status), event.durationMs)
  },

  loadHistoryAndTemplates: async () => {
    try {
      const [history, templates] = await Promise.all([
        api.listBuildHistory(),
        api.listTemplates(),
      ])
      set({ history, templates: sortTemplates(templates) })
    } catch (error) {
      set({ history: [], templates: [] })
      // 浏览器预览下没有后端，避免无意义的报错打扰
      if (isTauriRuntime()) {
        notifyError('加载历史与模板失败', getErrorMessage(error))
      }
    }
  },

  deleteHistory: async (historyId: string) => {
    try {
      await api.deleteBuildHistory(historyId)
      set((state) => ({
        history: state.history.filter((record) => record.id !== historyId),
      }))
      notifySuccess('已删除构建记录')
      return true
    } catch (error) {
      fail(getErrorMessage(error))
      return false
    }
  },

  rerunHistory: async (record: BuildHistoryRecord) => {
    const session = useBuildSessionStore.getState()
    if (session.isBusy()) {
      fail('构建进行中，请先停止当前构建再载入历史参数。')
      return false
    }
    // 历史记录可能属于其他项目：先切换项目，避免把 A 项目的参数套在 B 项目的模块树上
    if (get().project?.rootPath !== record.projectRoot) {
      await get().parseProjectPath(record.projectRoot)
      if (get().project?.rootPath !== record.projectRoot) {
        return false
      }
    }
    const latestSession = useBuildSessionStore.getState()
    if (latestSession.isBusy()) {
      fail('构建进行中，请先停止当前构建再载入历史参数。')
      return false
    }
    latestSession.reset()
    const project = get().project
    const selectedModules = project
      ? findModulesByPaths(project.modules, record.modulePath)
      : []
    const buildOptions = normalizeBuildOptions(
      record.buildOptions
        ? { ...record.buildOptions, editableCommand: record.command, commandLocked: true }
        : {
            ...createDefaultBuildOptions(record.projectRoot, record.modulePath),
            editableCommand: record.command,
            // 重跑必须执行历史上那条命令，锁定后避免被重新生成覆盖
            commandLocked: true,
          },
    )
    set({
      selectedModule: selectedModules[0],
      selectedModules,
      selectedModuleIds: selectedModules.map((moduleItem) => moduleItem.id),
      buildOptions,
      // 仅载入参数：旧记录的耗时与产物不回填，避免看起来像刚跑完
      artifacts: [],
      failedModules: [],
      preflight: undefined,
    })
    return true
  },

  retryFailedModules: async (modulePaths?: string[]) => {
    const paths = (modulePaths && modulePaths.length > 0 ? modulePaths : get().failedModules) ?? []
    const project = get().project
    if (!project) {
      fail('请先选择项目。')
      return false
    }
    if (paths.length === 0) {
      fail('没有可重试的失败模块信息。')
      return false
    }
    if (useBuildSessionStore.getState().isBusy()) {
      fail('构建进行中，请先停止当前构建再重试。')
      return false
    }
    const allModules = flattenModules(project.modules)
    const ids = paths
      .map((path) => {
        if (!path) return undefined
        return allModules.find((item) => item.relativePath === path)?.id
      })
      .filter((id): id is string => Boolean(id))
    // 解除命令锁定，让预览按缩小的模块范围重新生成实际执行的命令
    set((state) => ({
      buildOptions: {...state.buildOptions, commandLocked: false},
    }))
    if (paths.some((path) => path === '') || ids.length === 0) {
      get().selectAllProject()
    } else {
      get().setSelectedModules(ids)
    }
    return get().startBuild()
  },

  retryFailedModulesFromHistory: async (record: BuildHistoryRecord) => {
    const failedModules = record.failedModules ?? []
    if (failedModules.length === 0) {
      fail('该历史记录没有失败模块信息。')
      return false
    }
    if (useBuildSessionStore.getState().isBusy()) {
      fail('构建进行中，请先停止当前构建再重试。')
      return false
    }
    if (get().project?.rootPath !== record.projectRoot) {
      await get().parseProjectPath(record.projectRoot)
      if (get().project?.rootPath !== record.projectRoot) {
        return false
      }
    }
    const loaded = await get().rerunHistory(record)
    if (!loaded) return false
    return get().retryFailedModules(failedModules)
  },

  rerunHistoryNow: async (record: BuildHistoryRecord) => {
    const loaded = await get().rerunHistory(record)
    if (!loaded) {
      return false
    }
    await get().startBuild()
    return true
  },

  saveTemplate: async (name: string) => {
    const { buildOptions } = get()
    const environment = envStore().environment
    if (!buildOptions.projectRoot) {
      fail('请先选择项目。')
      return false
    }
    const template: BuildTemplate = {
      id: crypto.randomUUID(),
      name,
      projectRoot: buildOptions.projectRoot,
      modulePath: buildOptions.selectedModulePath,
      goals: buildOptions.goals,
      profiles: buildOptions.profiles,
      properties: buildOptions.properties,
      alsoMake: buildOptions.alsoMake,
      skipTests: buildOptions.skipTests,
      customArgs: buildOptions.customArgs,
      commonArgs: buildOptions.commonArgs,
      threadCount: buildOptions.threadCount,
      extraArgs: buildOptions.extraArgs,
      useMavenWrapper: environment?.useMavenWrapper ?? false,
      javaHome: environment?.javaHome,
      mavenHome: environment?.mavenHome,
      pinned: false,
    }
    try {
      await api.saveTemplate(template)
      await get().loadHistoryAndTemplates()
      notifySuccess('已保存构建模板', name)
      return true
    } catch (error) {
      fail(getErrorMessage(error))
      return false
    }
  },

  updateTemplate: async (template: BuildTemplate) => {
    try {
      await api.saveTemplate(template)
      await get().loadHistoryAndTemplates()
      return true
    } catch (error) {
      fail(getErrorMessage(error))
      return false
    }
  },

  applyTemplate: (template: BuildTemplate) => {
    const project = get().project
    // 模板带有自己的项目根目录，直接应用会把构建目标切到别的项目，
    // 且模块选择为空 —— 这里显式拒绝，要求先切换项目。
    if (project && template.projectRoot && template.projectRoot !== project.rootPath) {
      notifyError(
        '模板与当前项目不匹配',
        `该模板属于「${template.projectRoot}」，请先切换到该项目后再应用。`,
      )
      return
    }
    const selectedModules = project
      ? findModulesByPaths(project.modules, template.modulePath)
      : []
    set((state) => ({
      selectedModule: selectedModules[0],
      selectedModules,
      selectedModuleIds: selectedModules.map((moduleItem) => moduleItem.id),
      buildOptions: normalizeBuildOptions({
        ...state.buildOptions,
        projectRoot: template.projectRoot,
        selectedModulePath: template.modulePath,
        goals: template.goals,
        profiles: template.profiles,
        properties: template.properties,
        alsoMake: template.alsoMake,
        skipTests: template.skipTests,
        customArgs: template.customArgs,
        commonArgs: template.commonArgs,
        threadCount: template.threadCount,
        extraArgs: template.extraArgs,
        // 应用模板代表回到「按参数生成命令」，解除手工锁定
        commandLocked: false,
      }),
      artifacts: [],
      preflight: undefined,
    }))
    void get().refreshCommandPreview()
    notifySuccess('已应用构建模板', template.name)
  },

  deleteTemplate: async (templateId: string) => {
    try {
      await api.deleteTemplate(templateId)
      await get().loadHistoryAndTemplates()
      notifySuccess('已删除构建模板')
      return true
    } catch (error) {
      fail(getErrorMessage(error))
      return false
    }
  },

  removeArtifact: async (path: string, recordOnly?: boolean, projectRoot?: string) => {
    const ownerProjectRoot = projectRoot?.trim() || get().project?.rootPath
    // 物理删除必须有项目根目录做路径约束，缺失时后端会拒绝，这里提前给出明确提示
    if (!recordOnly && !ownerProjectRoot) {
      fail('缺少项目根目录，已拒绝删除文件。')
      return false
    }
    try {
      await api.deleteBuildArtifact(path, recordOnly, ownerProjectRoot)
    } catch (error) {
      fail(getErrorMessage(error))
      return false
    }
    const currentState = get()
    const changedHistoryRecords: BuildHistoryRecord[] = []
    const nextHistory = currentState.history.map((record) => {
      const nextArtifacts = record.artifacts?.filter((artifact) => artifact.path !== path)
      if ((nextArtifacts?.length ?? 0) === (record.artifacts?.length ?? 0)) {
        return record
      }
      const nextRecord = {
        ...record,
        artifacts: nextArtifacts ?? [],
      }
      changedHistoryRecords.push(nextRecord)
      return nextRecord
    })
    set((state) => ({
      artifacts: state.artifacts.filter((artifact) => artifact.path !== path),
      history: nextHistory,
    }))
    try {
      await Promise.all(changedHistoryRecords.map((record) => api.saveBuildHistory(record)))
    } catch (error) {
      fail(getErrorMessage(error))
    }
    return true
  },
}))

// 环境状态唯一来源是 useEnvironmentStore：方案应用、路径保存、重新探测都会改变环境，
// 这里统一触发命令预览刷新，组件里不再各自拼接「改环境 → 刷新预览」的编排。
useEnvironmentStore.subscribe((state, previous) => {
  if (state.environment === previous.environment && state.environmentSettings === previous.environmentSettings) {
    return
  }
  // 环境变化后旧的构建前检查结果作废
  if (useAppStore.getState().preflight) {
    useAppStore.setState({preflight: undefined})
  }
  const app = useAppStore.getState()
  // 项目解析期间由 parseProjectPath 自己冲刷；构建推进中重写命令没有意义
  if (app.loading || useBuildSessionStore.getState().isBusy()) {
    return
  }
  void app.refreshCommandPreview()
})
