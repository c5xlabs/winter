# Fixture formula for scripts/release-formula.sh: a stub winter 0.0.1 the script installs before it upgrades to the
# release under test. Rebuild the archive with (from a directory holding the stand-in executable named winter):
#   tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -cf - winter | xz -9 -T1 > winter-0.0.1.tar.xz
# then put the new sha256 below.
class Winter < Formula
  desc "Stub winter 0.0.1 used to prove the upgrade path"
  homepage "https://github.com/c5xlabs/winter"
  version "0.0.1"
  license "FSL-1.1-ALv2"
  url "https://example.invalid/winter-0.0.1.tar.xz"
  sha256 "5fd5153c85403b4d067e93618cd3b845063835361200ad886ae050369954e9f0"

  def install
    bin.install "winter"
  end
end
