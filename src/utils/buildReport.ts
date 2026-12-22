import type {BuildArtifact, BuildDiagnosis, BuildHistoryRecord} from '../types/domain'
import {formatBytes, formatDuration} from './buildStats'
import {diagnosisCategoryText} from './format'

interface ReportModel {
  status: string
  basicRows: Array<[string, string]>
  optionsRows: Array<[string, string]>
  artifacts: BuildArtifact[]
  diagnosis?: BuildDiagnosis
  failedModules: string[]
  command: string
  logPath?: string
}

const statusText: Record<BuildHistoryRecord['status'], string> = {
  SUCCESS: '成功',
  FAILED: '失败',
  CANCELLED: '已停止',
}

const buildModel = (record: BuildHistoryRecord): ReportModel => {
  const options = record.buildOptions
  const properties = Object.entries(options?.properties ?? {})
    .map(([key, value]) => `${key}=${String(value)}`)
    .join('，')
  const basicRows: Array<[string, string]> = [
    ['状态', statusText[record.status]],
    ['开始时间', new Date(record.createdAt).toLocaleString('zh-CN')],
    ['项目根目录', record.projectRoot],
    ['构建模块', record.moduleArtifactId ?? (record.modulePath || '全部项目')],
    ['耗时', formatDuration(record.durationMs)],
    ['Git 分支', record.gitBranch || '-'],
    [
      'Git 提交',
      record.gitCommitShortHash
        ? `${record.gitCommitShortHash}${record.gitCommitSubject ? ` ${record.gitCommitSubject}` : ''}`
        : '-',
    ],
    ['JDK', record.javaHome || '-'],
    ['Maven', record.useMavenWrapper ? 'Maven Wrapper' : record.mavenHome || '-'],
    ['日志文件', record.logPath || '-'],
  ]
  const optionsRows: Array<[string, string]> = [
    ['构建目标', options?.goals?.join(' ') || '-'],
    ['Profiles', options?.profiles?.join(',') || '-'],
    ['属性参数', properties || '-'],
    ['附加参数', options?.customArgs?.join(' ') || '-'],
    ['同时构建依赖模块', options?.alsoMake ? '是' : '否'],
    ['跳过测试', options?.skipTests ? '是' : '否'],
  ]
  return {
    status: statusText[record.status],
    basicRows,
    optionsRows,
    artifacts: record.artifacts ?? [],
    diagnosis: record.diagnosis,
    failedModules: record.failedModules ?? [],
    command: record.command,
    logPath: record.logPath,
  }
}

const markdownCell = (value: string) => value.replace(/\|/g, '\\|').replace(/\r?\n/g, ' ')

export function buildMarkdownReport(record: BuildHistoryRecord): string {
  const model = buildModel(record)
  const lines: string[] = ['# 构建报告', '']
  lines.push('## 基本信息', '', '| 项目 | 内容 |', '| --- | --- |')
  for (const [label, value] of model.basicRows) {
    lines.push(`| ${markdownCell(label)} | ${markdownCell(value)} |`)
  }
  lines.push('', '## 执行命令', '', '```bash', model.command, '```', '')
  lines.push('## 构建参数', '', '| 参数 | 值 |', '| --- | --- |')
  for (const [label, value] of model.optionsRows) {
    lines.push(`| ${markdownCell(label)} | ${markdownCell(value)} |`)
  }

  lines.push('', '## 构建产物', '')
  if (model.artifacts.length === 0) {
    lines.push('无产物。')
  } else {
    lines.push('| 文件名 | 大小 | 模块 | 路径 |', '| --- | --- | --- | --- |')
    for (const artifact of model.artifacts) {
      lines.push(
        `| ${markdownCell(artifact.fileName)} | ${formatBytes(artifact.sizeBytes)} | ${markdownCell(artifact.modulePath || '根项目')} | ${markdownCell(artifact.path)} |`,
      )
    }
  }

  if (model.failedModules.length > 0) {
    lines.push('', '## 失败模块', '')
    for (const modulePath of model.failedModules) {
      lines.push(`- ${modulePath || '根项目'}`)
    }
  }

  if (model.diagnosis) {
    const diagnosis = model.diagnosis
    lines.push('', '## 失败诊断', '')
    lines.push(`- **类型**：${diagnosisCategoryText[diagnosis.category]}`)
    lines.push(`- **摘要**：${diagnosis.summary}`)
    if (diagnosis.possibleCauses.length > 0) {
      lines.push('', '### 可能原因', '')
      for (const cause of diagnosis.possibleCauses) lines.push(`- ${cause}`)
    }
    if (diagnosis.suggestedActions.length > 0) {
      lines.push('', '### 建议动作', '')
      for (const action of diagnosis.suggestedActions) lines.push(`- ${action}`)
    }
    if (diagnosis.keywordLines.length > 0) {
      lines.push('', '### 关键日志', '')
      for (const line of diagnosis.keywordLines) lines.push(`> ${line}`)
    }
  }

  return `${lines.join('\n')}\n`
}

const escapeHtml = (value: string) =>
  value
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')

const htmlRows = (rows: Array<[string, string]>) =>
  rows
    .map(([label, value]) => `<tr><th>${escapeHtml(label)}</th><td>${escapeHtml(value)}</td></tr>`)
    .join('')

export function buildHtmlReport(record: BuildHistoryRecord): string {
  const model = buildModel(record)
  const artifactsHtml = model.artifacts.length === 0
    ? '<p class="muted">无产物。</p>'
    : `<table><thead><tr><th>文件名</th><th>大小</th><th>模块</th><th>路径</th></tr></thead><tbody>${model.artifacts
        .map(
          (artifact) =>
            `<tr><td>${escapeHtml(artifact.fileName)}</td><td>${escapeHtml(formatBytes(artifact.sizeBytes))}</td><td>${escapeHtml(artifact.modulePath || '根项目')}</td><td class="mono">${escapeHtml(artifact.path)}</td></tr>`,
        )
        .join('')}</tbody></table>`
  const failedHtml = model.failedModules.length === 0
    ? ''
    : `<h2>失败模块</h2><ul>${model.failedModules
        .map((modulePath) => `<li>${escapeHtml(modulePath || '根项目')}</li>`)
        .join('')}</ul>`
  const diagnosis = model.diagnosis
  const diagnosisHtml = diagnosis
    ? `<h2>失败诊断</h2><p><strong>类型：</strong>${escapeHtml(diagnosisCategoryText[diagnosis.category])}</p><p><strong>摘要：</strong>${escapeHtml(diagnosis.summary)}</p>${
        diagnosis.possibleCauses.length > 0
          ? `<h3>可能原因</h3><ul>${diagnosis.possibleCauses.map((item) => `<li>${escapeHtml(item)}</li>`).join('')}</ul>`
          : ''
      }${
        diagnosis.suggestedActions.length > 0
          ? `<h3>建议动作</h3><ul>${diagnosis.suggestedActions.map((item) => `<li>${escapeHtml(item)}</li>`).join('')}</ul>`
          : ''
      }${
        diagnosis.keywordLines.length > 0
          ? `<h3>关键日志</h3><pre>${escapeHtml(diagnosis.keywordLines.join('\n'))}</pre>`
          : ''
      }`
    : ''

  return `<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>构建报告 - ${escapeHtml(record.projectRoot)}</title>
<style>
body{font-family:Inter,"Segoe UI","Microsoft YaHei",system-ui,sans-serif;margin:0;padding:24px;color:#171717;background:#fafafa;line-height:1.6}
main{max-width:960px;margin:0 auto;background:#fff;border:1px solid #eaeaea;border-radius:8px;padding:24px}
h1{font-size:20px;margin:0 0 16px}h2{font-size:16px;margin:24px 0 8px}h3{font-size:14px;margin:16px 0 6px}
table{width:100%;border-collapse:collapse;font-size:13px;margin:8px 0}th,td{border:1px solid #eaeaea;padding:6px 8px;text-align:left;vertical-align:top}
th{background:#f5f5f5;font-weight:500}pre{background:#0a0a0a;color:#d4d4d4;padding:12px;border-radius:6px;overflow:auto;font-size:12px}
.mono{font-family:"Consolas","Cascadia Code",monospace;font-size:12px}.muted{color:#666}
</style>
</head>
<body>
<main>
<h1>构建报告</h1>
<h2>基本信息</h2>
<table><tbody>${htmlRows(model.basicRows)}</tbody></table>
<h2>执行命令</h2>
<pre>${escapeHtml(model.command)}</pre>
<h2>构建参数</h2>
<table><tbody>${htmlRows(model.optionsRows)}</tbody></table>
<h2>构建产物</h2>
${artifactsHtml}
${failedHtml}
${diagnosisHtml}
</main>
</body>
</html>
`
}
