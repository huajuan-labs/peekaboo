cask "peekaboo" do
  version "0.2.0"
  sha256 "8c9b2ca1d2124bb430fd876a86360beedbcbd62f7cfc99d39e97d2e6d607163f"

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
