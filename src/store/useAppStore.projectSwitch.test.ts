import {beforeEach, describe, expect, it, vi} from 'vitest'
import {useAppStore} from './useAppStore'
import {useBuildSessionStore} from './useBuildSessionStore'
import {useEnvironmentStore} from './useEnvironmentStore'
import {useGitStore} from './useGitStore'
import {createDefaultBuildOptions} from '@/services/tauri-api'
import type {BuildEnvironment, GitRepositoryStatus, MavenProject} from '@/types/domain'

const {
  parseMock,
  detectMock,
  previewMock,
  saveProjectMock,
  checkGitMock,
  listCommitsMock,
} = vi.hoisted(() => ({
  parseMock: vi.fn(),
  detectMock: vi.fn(),
  previewMock: vi.fn(),
  saveProjectMock: vi.fn(),
  checkGitMock: vi.fn(),
  listCommitsMock: vi.fn(),
}))

vi.mock('@/services/tauri-api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/services/tauri-api')>()
  return {
    ...actual,
    api: {
      ...actual.api,
      parseMavenProject: (rootPath: string) => parseMock(rootPath),
      detectEnvironment: (rootPath: string, forceRefresh?: boolean) =>
        detectMock(rootPath, forceRefresh),
      buildCommandPreview: () => previewMock(),
      saveLastProjectPath: (rootPath: string) => saveProjectMock(rootPath),
      checkGitStatus: (rootPath: string) => checkGitMock(rootPath),
      listGitCommits: (rootPath: string, limit?: number) =>
        listCommitsMock(rootPath, limit),
    },
  }
})

const deferred = <T,>() => {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((resolver) => {
    resolve = resolver
  })
  return {promise, resolve}
}

const projectOf = (rootPath: string): MavenProject =>
  ({
    rootPath,
    rootPomPath: `${rootPath}/pom.xml`,
    artifactId: 'demo',
    modules: [],
  }) as MavenProject

const environmentOf = (): BuildEnvironment =>
  ({
    javaSource: 'auto',
    mavenSource: 'auto',
    settingsXmlSource: 'auto',
    localRepoSource: 'auto',
    wrapperSource: 'auto',
    gitSource: 'auto',
    status: 'ok',
    errors: [],
    hasMavenWrapper: false,
    useMavenWrapper: false,
  }) as BuildEnvironment

const gitStatusOf = (rootPath: string): GitRepositoryStatus => ({
  isGitRepo: true,
  branch: rootPath,
  branches: [],
  aheadCount: 0,
  behindCount: 0,
  hasRemoteUpdates: false,
  hasLocalChanges: false,
})

describe('项目切换竞态保护', () => {
  beforeEach(() => {
    parseMock.mockReset()
    detectMock.mockReset()
    previewMock.mockReset()
    saveProjectMock.mockReset()
    checkGitMock.mockReset()
    listCommitsMock.mockReset()

    detectMock.mockResolvedValue(environmentOf())
    previewMock.mockResolvedValue('mvn.cmd clean package')
    saveProjectMock.mockResolvedValue(undefined)
    checkGitMock.mockImplementation(async (rootPath: string) => gitStatusOf(rootPath))
    listCommitsMock.mockResolvedValue([])

    useBuildSessionStore.getState().reset()
    useEnvironmentStore.setState({
      environment: undefined,
      environmentSettings: undefined,
      activeProjectRoot: '',
    })
    useGitStore.getState().resetForProject()
    useAppStore.setState({
      project: undefined,
      selectedModule: undefined,
      selectedModules: [],
      selectedModuleIds: [],
      buildOptions: createDefaultBuildOptions(),
      logs: [],
      artifacts: [],
      history: [],
      templates: [],
      loading: false,
    })
  })

  it('快速连续切换项目时，先发后到的旧项目解析结果被丢弃', async () => {
    const first = deferred<MavenProject>()
    const second = deferred<MavenProject>()
    parseMock.mockImplementation((rootPath: string) =>
      rootPath === 'D:/repo/a' ? first.promise : second.promise,
    )

    const firstParse = useAppStore.getState().parseProjectPath('D:/repo/a')
    const secondParse = useAppStore.getState().parseProjectPath('D:/repo/b')

    second.resolve(projectOf('D:/repo/b'))
    await secondParse
    expect(useAppStore.getState().project?.rootPath).toBe('D:/repo/b')
    expect(useAppStore.getState().loading).toBe(false)
    expect(useEnvironmentStore.getState().activeProjectRoot).toBe('D:/repo/b')

    first.resolve(projectOf('D:/repo/a'))
    await firstParse

    expect(useAppStore.getState().project?.rootPath).toBe('D:/repo/b')
    expect(useAppStore.getState().loading).toBe(false)
    expect(useEnvironmentStore.getState().activeProjectRoot).toBe('D:/repo/b')
    expect(useEnvironmentStore.getState().environment).toEqual(environmentOf())
  })

  it('切换项目后，旧项目迟到的 Git 状态不会覆盖新项目', async () => {
    useAppStore.setState({project: projectOf('D:/repo/a')})
    const staleStatus = deferred<GitRepositoryStatus>()
    checkGitMock.mockImplementationOnce(() => staleStatus.promise)

    const check = useGitStore.getState().checkGitStatus('D:/repo/a')
    // 模拟 parseProjectPath 切换项目时的清理
    useGitStore.getState().resetForProject()
    useAppStore.setState({project: projectOf('D:/repo/b')})

    staleStatus.resolve(gitStatusOf('D:/repo/a'))
    await check

    expect(useGitStore.getState().gitStatus).toBeUndefined()
    expect(useGitStore.getState().gitChecking).toBe(false)
  })

  it('载入其他项目的历史参数时先切换项目并锁定命令', async () => {
    useAppStore.setState({
      project: projectOf('D:/repo/b'),
      buildOptions: createDefaultBuildOptions('D:/repo/b', ''),
    })
    parseMock.mockResolvedValueOnce(projectOf('D:/repo/a'))

    const loaded = await useAppStore.getState().rerunHistory({
      id: 'history-1',
      createdAt: new Date().toISOString(),
      projectRoot: 'D:/repo/a',
      modulePath: '',
      command: 'mvn.cmd clean package',
      status: 'SUCCESS',
      durationMs: 1000,
      useMavenWrapper: false,
    })

    expect(loaded).toBe(true)
    expect(parseMock).toHaveBeenCalledWith('D:/repo/a')
    expect(useAppStore.getState().project?.rootPath).toBe('D:/repo/a')
    expect(useAppStore.getState().buildOptions.projectRoot).toBe('D:/repo/a')
    expect(useAppStore.getState().buildOptions.commandLocked).toBe(true)
    expect(useAppStore.getState().buildOptions.editableCommand).toBe('mvn.cmd clean package')
  })
})
