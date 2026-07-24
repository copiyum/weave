'use strict'

function linuxLibc() {
  if (process.platform !== 'linux') return ''
  return process.report?.getReport().header.glibcVersionRuntime ? 'gnu' : 'musl'
}

const suffix =
  process.platform === 'linux'
    ? `linux-${process.arch}-${linuxLibc()}`
    : `${process.platform}-${process.arch}${
        process.platform === 'win32' ? '-msvc' : ''
      }`

const supported = new Set([
  'darwin-arm64',
  'darwin-x64',
  'linux-arm64-gnu',
  'linux-arm64-musl',
  'linux-x64-gnu',
  'linux-x64-musl',
  'win32-x64-msvc',
])

if (!supported.has(suffix)) {
  throw new Error(`Unsupported platform: ${process.platform}-${process.arch}`)
}

let binding
try {
  binding = require(`./weave.${suffix}.node`)
} catch (localCause) {
  try {
    binding = require(`@project-weave/node-${suffix}`)
  } catch (packageCause) {
    const error = new Error(`Cannot load native binding for ${suffix}`)
    error.cause = packageCause
    error.localCause = localCause
    throw error
  }
}

const asyncMethods = [
  'activationDryRun',
  'activateModel',
  'modelHistory',
  'write',
  'batchCheck',
  'runAssertions',
  'listObjects',
  'listSubjects',
  'readRelationships',
  'deleteRelationships',
  'backup',
  'exportLogical',
  'pruneHistory',
  'verifyIntegrity',
  'clearStaleReaders',
]

function normalizeError(error) {
  const match = /^\[(WEAVE_[A-Z_]+)\] /.exec(error?.message)
  if (match) {
    error.code = match[1]
    error.message = error.message.slice(match[0].length)
  }
  throw error
}

for (const name of asyncMethods) {
  const native = binding.WeaveEngine.prototype[name]
  if (native) {
    binding.WeaveEngine.prototype[name] = function (...args) {
      return native.apply(this, args).catch(normalizeError)
    }
  }
}

for (const name of [
  'importLogical',
  'inspectStore',
  'planMigration',
  'migrateStore',
  'restoreBackup',
]) {
  const native = binding[name]
  if (native) {
    binding[name] = (...args) => native(...args).catch(normalizeError)
  }
}

module.exports = binding
