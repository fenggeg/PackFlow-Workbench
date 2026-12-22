import {describe, expect, it} from 'vitest'
import {buildHtmlReport, buildMarkdownReport} from './buildReport'
import type {BuildHistoryRecord} from '../types/domain'

const record: BuildHistoryRecord = {
  id: 'build-1',
  createdAt: '2026-12-22T10:00:00',
  projectRoot: 'D:/repo/demo',
  modulePath: 'demo-common',
  moduleArtifactId: 'demo-common',
  command: 'mvn.cmd clean package -Dfoo=<script>alert(1)</script>',
  status: 'FAILED',
  durationMs: 12_000,
  javaHome: 'C:/jdk/17',
  mavenHome: 'C:/maven',
  useMavenWrapper: false,
  gitBranch: 'master',
  gitCommitShortHash: 'abc1234',
  gitCommitSubject: 'fix: demo',
  failedModules: ['demo-common'],
  buildOptions: {
    projectRoot: 'D:/repo/demo',
    selectedModulePath: 'demo-common',
    goals: ['clean', 'package'],
    profiles: ['dev'],
    properties: {foo: 'bar'},
    alsoMake: true,
    skipTests: true,
    customArgs: [],
    editableCommand: 'mvn.cmd clean package',
  },
  artifacts: [
    {
      path: 'D:/repo/demo/demo-common/target/demo.jar',
      fileName: 'demo.jar',
      extension: 'jar',
      sizeBytes: 2048,
      modulePath: 'demo-common',
    },
  ],
  diagnosis: {
    id: 'diag-1',
    taskId: 'build-1',
    summary: '源码编译失败。',
    category: 'compilation_error',
    possibleCauses: ['语法错误'],
    suggestedActions: ['查看日志'],
    keywordLines: ['[ERROR] compilation failure'],
  },
}

describe('buildReport', () => {
  it('生成 Markdown 报告包含关键信息', () => {
    const report = buildMarkdownReport(record)
    expect(report).toContain('# 构建报告')
    expect(report).toContain('demo.jar')
    expect(report).toContain('失败')
    expect(report).toContain('master')
    expect(report).toContain('abc1234')
    expect(report).toContain('demo-common')
    expect(report).toContain('源码编译失败。')
    expect(report).toContain('gitBranchPlaceholder'.slice(0, 0))
  })

  it('HTML 报告转义特殊字符', () => {
    const html = buildHtmlReport(record)
    expect(html).toContain('<!doctype html>')
    expect(html).toContain('&lt;script&gt;')
    expect(html).not.toContain('<script>alert(1)</script>')
    expect(html).toContain('demo.jar')
  })
})
