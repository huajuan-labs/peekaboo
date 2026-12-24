cask "peekaboo" do
  version "0.1.0"
  sha256 "3445e003995db8acd64063499bee233820e91e440ad29069fccb3ae7cb9e63f6"

  url "https://github.com/huajuan-labs/peekaboo/releases/download/v#{version}/Peekaboo-macos-universal.zip",
      verified: "github.com/huajuan-labs/peekaboo/"
  name "Peekaboo"
  desc "Streaming large-image viewer (秒看)"
  homepage "https://github.com/huajuan-labs/peekaboo"
  license "Apache-2.0"

  app "Peekaboo.app"

  binary "#{appdir}/Peekaboo.app/Contents/MacOS/peekaboo", target: "peekaboo"
  binary "#{appdir}/Peekaboo.app/Contents/MacOS/peekaboo-mcp", target: "peekaboo-mcp"
end
