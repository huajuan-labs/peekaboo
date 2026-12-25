cask "peekaboo" do
  version "0.1.0"
  sha256 "f7a238bf7ed9f55c77fc8a99a007fda0532101675267b678df88f1c918593d01"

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
