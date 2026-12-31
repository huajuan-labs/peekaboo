cask "peekaboo" do
  version "0.3.0"
  sha256 "a68b80179b1afaee0c24c5ee12c8252e5d8d224e8894f6a6919bee269e125ec4"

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
