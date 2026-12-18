# The files of the default speech-to-text model (`nemo-parakeet-tdt-0.6b-v3`,
# int8), in the layout that `onnx-asr` loads from a directory. A fixed revision
# and fixed hashes, so that the panel does not download a model at run time.
{
  lib,
  fetchurl,
  runCommand,
}:

let
  repo = "istupakov/parakeet-tdt-0.6b-v3-onnx";
  rev = "12905fe4f1766394867ef901b8ef4673a1f4fe2b";

  files =
    lib.mapAttrs
      (
        name: hash:
        fetchurl {
          url = "https://huggingface.co/${repo}/resolve/${rev}/${name}";
          inherit hash;
        }
      )
      {
        "config.json" = "sha256-6qtSAAm5cvsnii7NrbgGYQMarH0UzaiyO2qJ7v4d3Rw=";
        "vocab.txt" = "sha256-1YVEZ56kvGrFY9H1Ret9R0vWz6Rn8KbiwdwcfTfjw10=";
        "encoder-model.int8.onnx" = "sha256-6NStnjnzLT+nXXtoi9El+55ORx+E72MyVNhAeYLIBkI=";
        "decoder_joint-model.int8.onnx" = "sha256-9HZTuITfjj/4+4FTFAOYwuPLx275DRJl4gUQQeaCLCw=";
      };
in
runCommand "parakeet-tdt-0.6b-v3-onnx-int8"
  {
    meta = {
      description = "NVIDIA Parakeet TDT 0.6B v3 speech-to-text model, ONNX int8";
      homepage = "https://huggingface.co/${repo}";
      license = lib.licenses.cc-by-40;
      platforms = lib.platforms.all;
    };
  }
  ''
    mkdir $out
    ${lib.concatStrings (lib.mapAttrsToList (name: file: "ln -s ${file} $out/${name}\n") files)}
  ''
