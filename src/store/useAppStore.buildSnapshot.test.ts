import {beforeEach, describe, expect, it, vi} from 'vitest'
import {useAppStore} from './useAppStore'
import {useBuildSessionStore} from './useBuildSessionStore'
import {useEnvironmentStore} from './useEnvironmentStore'
import {createDefaultBuildOptions} from '@/services/tauri-api'
import type {
  BuildEnvironment,
  BuildHistoryRecord,
  BuildOptions,
  MavenProject,
} from '@/types/domain'

const {
  previewMock,
  preflightMock,
  startBuildMock,
  scanArtifactsMock,
  saveHistoryMock,
  listHistoryMock,
  listTemplatesMock,
} = vi.hoisted(() => ({
  previewMock: vi.fn(),
  preflightMock: vi.fn(),
  startBuildMock: vi.fn(),
  scanArtifactsMock: vi.fn(),
  saveHistoryMock: vi.fn(),
  listHistoryMock: vi.fn(),
  listTemplatesMock: vi.fn(),
}))

vi.mock('@/services/tauri-api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/services/tauri-api')>()
  return {
    ...actual,
    api: {
      ...actual.api,
      buildCommandPreview: () => previewMock(),
      preflightBuild: () => preflightMock(),
      startBuild: () => startBuildMock(),
      scanBuildArtifacts: () => scanArtifactsMock(),
      saveBuildHistory: (record: BuildHistoryRecord) => saveHistoryMock(record),
      listBuildHistory: () => listHistoryMock(),
      listTemplates: () => listTemplatesMock(),
    },
  }
})

const environment = {
  javaHome: 'C:/jdk/17',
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
} as BuildEnvironment

const project = {
  rootPath: 'D:/repo/scs',
  rootPomPath: 'D:/repo/scs/pom.xml',
  artifactId: 'scs',
  modules: [],
} as MavenProject

const waitFor = async (predicate: () => boolean) => {
  for (let attempt = 0; attempt < 100 && !predicate(); attempt += 1) {
    await new Promise((resolve) => setTimeout(resolve, 10))
  }
}

describe('useAppStore 构建启动快照', () => {
  beforeEach(() => {
    previewMock.mockReset()
    preflightMock.mockReset()
    startBuildMock.mockReset()
    scanArtifactsMock.mockReset()
    saveHistoryMock.mockReset()
    listHistoryMock.mockReset()
    listTemplatesMock.mockReset()

    previewMock.mockResolvedValue('mvn.cmd clean package')
    preflightMock.mockResolvedValue({ok: true, checks: []})
    startBuildMock.mockResolvedValue('build-1')
    scanArtifactsMock.mockResolvedValue([])
    saveHistoryMock.mockResolvedValue(undefined)
    listHistoryMock.mockResolvedValue([])
    listTemplatesMock.mockResolvedValue([])

    useBuildSessionStore.getState().reset()
    useEnvironmentStore.setState({environment})
    useAppStore.setState({
      project,
      selectedModule: undefined,
      selectedModules: [],
      selectedModuleIds: [],
      logs: [],
      diagnosis: undefined,
      artifacts: [],
      history: [],
      templates: [],
      buildOptions: {
        ...createDefaultBuildOptions(project.rootPath, ''),
        editableCommand: 'mvn.cmd clean package -DskipTests',
        // 锁定命令：避免预览 mock 回写生成命令，模拟用户实际执行的起始命令
        commandLocked: true,
      } as BuildOptions,
    })
  })

  it('构建历史记录使用启动时的参数快照，而不是结束时的界面状态', async () => {
    await useAppStore.getState().startBuild()
    expect(useBuildSessionStore.getState().buildId).toBe('build-1')

    // 构建运行期间修改当前参数：不应影响本次构建的历史记录
    useAppStore.getState().setEditableCommand('mvn.cmd clean package -Dmodified=true')

    useAppStore.getState().finishBuild({
      buildId: 'build-1',
      status: 'SUCCESS',
      durationMs: 1200,
    })

    await waitFor(() => saveHistoryMock.mock.calls.length > 0)
    const saved = saveHistoryMock.mock.calls[0]?.[0] as BuildHistoryRecord
    expect(saved.command).toBe('mvn.cmd clean package -DskipTests')
    expect(saved.buildOptions?.editableCommand).toBe('mvn.cmd clean package -DskipTests')
  })
})
