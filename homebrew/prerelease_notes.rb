#!/usr/bin/env ruby
# frozen_string_literal: true

# Rewrite a prerelease's GitHub Release body so it stops advertising a
# Homebrew install it cannot deliver.
#
#   ruby homebrew/prerelease_notes.rb < body.md > notes.md
#
# dist writes an "Install prebuilt binaries via Homebrew" subsection into
# every release body it creates, prerelease or not, because the workspace
# lists "homebrew" among its installers. The tap-publish job never pushes a
# prerelease formula, so on a prerelease that subsection points at whatever
# stable release the tap happens to serve. This replaces the subsection (its
# heading through the line before the next heading, fenced code included)
# with a note saying so. A body without the subsection passes through byte
# for byte, so running the script twice is a no-op.

HOMEBREW_HEADING = /\A###\s+Install prebuilt binaries via Homebrew\s*\z/
HEADING = /\A\#{1,3}\s/
FENCE = /\A(```|~~~)/

NOTE = [
  "### Homebrew",
  "",
  "Prereleases are not published to the Homebrew tap: `brew install dokterbob/localdb/localdb`",
  "keeps resolving to the latest stable release. Use the shell installer above or a tarball from",
  "the download table below.",
  ""
].freeze

# `each_line` keeps the terminators, so untouched lines are emitted verbatim.
lines = $stdin.read.each_line.to_a
start = lines.index { |line| HOMEBREW_HEADING.match?(line.chomp) }

if start.nil?
  warn "prerelease_notes.rb: no Homebrew install section in the release body; passing it through unchanged"
  print lines.join
  exit
end

# GitHub stores release bodies with CRLF; the note adopts whatever the body uses.
eol = lines[start][/\r?\n\z/] || "\n"

stop = lines.length
in_fence = false
((start + 1)...lines.length).each do |i|
  line = lines[i].chomp
  in_fence = !in_fence if FENCE.match?(line)
  next if in_fence
  next unless HEADING.match?(line)

  stop = i
  break
end

print (lines[0...start] + NOTE.map { |line| line + eol } + lines[stop..]).join
