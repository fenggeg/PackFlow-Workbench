import {create} from 'zustand'
import {listen} from '@tauri-apps/api/event'
import {api, isTauriRuntime} from '@/services/tauri-api'
import type {
  ConflictScanProgress,
  DependencyConflictResult,
  DependencySnapshot,
} from '@/types/domain'
import {diffDependencySnapshots, type DependencyDiff} from '@/utils/dependencyDiff'
import {getErrorMessage} from '@/utils/errors'
import {notifyError, notifyInfo} from './useFeedbackStore'

interface DependencyState {
  scanning: boolean
  elapsed: number
  progress?: ConflictScanProgress
  result?: DependencyConflictResult
  error?: string
  scannedRootPath?: string
  /** 各项目最近一次扫描保存的依赖基线 */
  snapshots: Record<string, DependencySnapshot>
  /** 本次扫描相对上次基线的变化 */
  diff?: DependencyDiff
  /** 本次扫描前是否存在可对比的基线 */
  baselineAvailable: boolean
  startScan: (rootPath: string) => Promise<void>
  cancelScan: () => void
  clearBaseline: () => void
  clear: () => void
}

const SNAPSHOT_STORAGE_KEY = 'packflow-dependency-snapshots-v1'

const loadSnapshots = (): Record<string, DependencySnapshot> => {
  if (typeof localStorage === 'undefined') return {}
  try {
    const raw = localStorage.getItem(SNAPSHOT_STORAGE_KEY)
    if (!raw) return {}
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object') return {}
    const result: Record<string, DependencySnapshot> = {}
    for (const [rootPath, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (!value || typeof value !== 'object') continue
      const entries = (value as {entries?: unknown}).entries
      if (!Array.isArray(entries)) continue
      result[rootPath] = {
        entries: entries.filter(
          (entry): entry is DependencySnapshot['entries'][number] =>
            Boolean(entry)
            && typeof entry === 'object'
            && typeof (entry as {moduleId?: unknown}).moduleId === 'string'
            && typeof (entry as {groupId?: unknown}).groupId === 'string'
            && typeof (entry as {artifactId?: unknown}).artifactId === 'string'
            && typeof (entry as {version?: unknown}).version === 'string',
        ),
      }
    }
    return result
  } catch {
    return {}
  }
}

const saveSnapshots = (snapshots: Record<string, DependencySnapshot>) => {
  if (typeof localStorage === 'undefined') return
  try {
    localStorage.setItem(SNAPSHOT_STORAGE_KEY, JSON.stringify(snapshots))
  } catch {
    // localStorage 不可用时只保留内存中的基线
  }
}

/**
 * 扫描状态提升到 store：
 * 1) 切换侧边栏页签（Radix Tabs 会卸载非激活面板）不会丢失进度与结果
 * 2) 事件监听在 store 层注册一次，不随组件挂载/卸载反复解绑
 */
let progressUnlisten: (() => void) | null = null
let elapsedTimer: ReturnType<typeof setInterval> | null = null
/** 每次扫描的令牌，用于丢弃「已放弃等待」的过期结果 */
let activeToken = 0

const stopElapsedTimer = () => {
  if (elapsedTimer) {
    clearInterval(elapsedTimer)
    elapsedTimer = null
  }
}

const ensureProgressListener = async () => {
  if (progressUnlisten || !isTauriRuntime()) return
  try {
    progressUnlisten = await listen<ConflictScanProgress>(
      'dependency-conflict-progress',
      (event) => {
        useDependencyStore.setState({progress: event.payload})
      },
    )
  } catch {
    // 浏览器预览下监听失败可忽略
  }
}

export const useDependencyStore = create<DependencyState>((set, get) => ({
  scanning: false,
  elapsed: 0,
  snapshots: loadSnapshots(),
  baselineAvailable: false,

  startScan: async (rootPath: string) => {
    if (get().scanning) return

    const token = ++activeToken
    void ensureProgressListener()
    set({
      scanning: true,
      elapsed: 0,
      progress: undefined,
      result: undefined,
      error: undefined,
      diff: undefined,
      baselineAvailable: false,
      scannedRootPath: rootPath,
    })

    stopElapsedTimer()
    elapsedTimer = setInterval(() => {
      // 仅当前扫描仍在等待时才累加，避免放弃等待后继续跳动
      if (token === activeToken) {
        set((state) => ({elapsed: state.elapsed + 1}))
      }
    }, 1000)

    try {
      const data = await api.detectDependencyConflicts(rootPath)
      if (token !== activeToken) return
      let diff: DependencyDiff | undefined
      let baselineAvailable = false
      if (data.snapshot) {
        const previous = get().snapshots[rootPath]
        if (previous) {
          diff = diffDependencySnapshots(previous, data.snapshot)
          baselineAvailable = true
        }
        const snapshots = {...get().snapshots, [rootPath]: data.snapshot}
        set({snapshots})
        saveSnapshots(snapshots)
      }
      set({result: data, diff, baselineAvailable, scanning: false})
      if (!data.hasConflicts) {
        notifyInfo('未发现依赖冲突')
      }
    } catch (error) {
      if (token !== activeToken) return
      const message = getErrorMessage(error)
      set({error: message, scanning: false})
      notifyError('依赖冲突扫描失败', message)
    } finally {
      if (token === activeToken) {
        stopElapsedTimer()
        set({scanning: false})
      }
    }
  },

  cancelScan: () => {
    if (!get().scanning) return
    // 后端现在有真正的中断命令：先终止 mvn 进程树，再放弃等待
    activeToken += 1
    stopElapsedTimer()
    set({scanning: false, progress: undefined, elapsed: 0})
    void api
      .cancelDependencyScan()
      .then((killed) => {
        notifyInfo(
          '已取消依赖冲突扫描',
          killed ? '已终止 dependency:tree 进程。' : '扫描进程已结束，结果不会写入面板。',
        )
      })
      .catch(() => {
        notifyInfo('已放弃等待本次扫描', '结果不会写入面板。')
      })
  },

  clearBaseline: () => {
    const rootPath = get().scannedRootPath
    if (!rootPath) return
    const snapshots = {...get().snapshots}
    delete snapshots[rootPath]
    set({snapshots, diff: undefined, baselineAvailable: false})
    saveSnapshots(snapshots)
  },

  clear: () => {
    activeToken += 1
    stopElapsedTimer()
    set({
      scanning: false,
      elapsed: 0,
      progress: undefined,
      result: undefined,
      error: undefined,
      diff: undefined,
      baselineAvailable: false,
    })
  },
}))
