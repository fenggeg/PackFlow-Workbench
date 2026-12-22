import {describe, expect, it} from 'vitest'
import {
  extractFailedModuleArtifacts,
  resolveFailedModulePaths,
} from './failedModules'
import type {MavenModule} from '../types/domain'

const moduleOf = (artifactId: string, relativePath: string): MavenModule => ({
  id: relativePath || '.',
  artifactId,
  relativePath,
  pomPath: `${relativePath || '.'}/pom.xml`,
  packaging: 'jar',
})

describe('failedModules', () => {
  it('从 goal 执行失败行提取 artifactId', () => {
    const artifacts = extractFailedModuleArtifacts([
      '[ERROR] Failed to execute goal org.apache.maven.plugins:maven-compiler-plugin:3.11.0:compile (default-compile) on project scs-common: Compilation failure',
    ])
    expect(artifacts).toEqual(['scs-common'])
  })

  it('从 Reactor Summary 提取失败模块', () => {
    const artifacts = extractFailedModuleArtifacts([
      '[INFO] Reactor Summary for demo 1.0:',
      '[INFO] demo-common ..................................... SUCCESS [  1.2 s]',
      '[ERROR] demo-service ................................... FAILURE [  2.3 s]',
      '[ERROR] demo-web ....................................... SKIPPED',
      '[INFO] BUILD FAILURE',
    ])
    expect(artifacts).toEqual(['demo-service'])
  })

  it('支持带引号的项目名并去重', () => {
    const artifacts = extractFailedModuleArtifacts([
      "on project 'my-module': failed",
      'Failed to execute goal x:y on project my-module: error',
    ])
    expect(artifacts).toEqual(['my-module'])
  })

  it('映射为模块相对路径并忽略未知模块', () => {
    const modules = [moduleOf('scs-common', 'scs-common'), moduleOf('scs-gateway', 'gateway')]
    expect(resolveFailedModulePaths(['scs-gateway', 'unknown', 'scs-common'], modules)).toEqual([
      'gateway',
      'scs-common',
    ])
  })

  it('根聚合模块映射为空路径', () => {
    const modules = [moduleOf('child', 'child')]
    expect(resolveFailedModulePaths(['root-project'], modules, 'root-project')).toEqual([''])
  })
})
