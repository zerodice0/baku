#include "bsg_reader.h"

#include <bit>
#include <filesystem>
#include <string_view>
#include <iostream>
#include <iterator>
#include <limits>
#include <stdexcept>

#ifdef _WIN32
#  include <fcntl.h>
#  include <io.h>
#endif

#ifdef WITH_OSL
#  include <OpenImageIO/errorhandler.h>
#  include <OpenImageIO/sysutil.h>
#  include <OSL/oslcomp.h>
#  include <OSL/oslquery.h>
#endif

namespace ba {

#ifdef WITH_OSL
namespace {

class CompilerMessages : public OSL::ErrorHandler {
 public:
  std::string text;

  void operator()(int, const std::string &message) override
  {
    if (!text.empty()) {
      text += '\n';
    }
    text += message;
  }
};

void write_u32(uint32_t value)
{
  const char bytes[] = {char(value), char(value >> 8), char(value >> 16), char(value >> 24)};
  std::cout.write(bytes, sizeof(bytes));
}

void write_text(std::string_view value)
{
  require(value.size() <= std::numeric_limits<uint32_t>::max(), "OSL compiler response overflow");
  write_u32(uint32_t(value.size()));
  std::cout.write(value.data(), value.size());
}

std::string_view metadata(const OSL::OSLQuery::Parameter &param, std::string_view key)
{
  for (const auto &meta : param.metadata) {
    if (meta.name.c_str() == key && !meta.sdefault.empty()) {
      return meta.sdefault.front().c_str();
    }
  }
  return {};
}

uint32_t parameter_type(const OSL::OSLQuery::Parameter &param)
{
  using OSL::TypeDesc;
  if (param.varlenarray || param.isstruct || param.type.arraylen > 1) {
    return 0;
  }
  if (param.isclosure) {
    return 1;
  }
  switch (param.type.vecsemantics) {
    case TypeDesc::COLOR: return 2;
    case TypeDesc::POINT: return 3;
    case TypeDesc::VECTOR: return 4;
    case TypeDesc::NORMAL: return 5;
    default: break;
  }
  if (param.type.aggregate == TypeDesc::SCALAR) {
    switch (param.type.basetype) {
      case TypeDesc::INT: return 6;
      case TypeDesc::FLOAT: return 7;
      case TypeDesc::STRING: return 8;
      default: break;
    }
  }
  return 0;
}

void write_parameter(const OSL::OSLQuery::Parameter &param)
{
  const uint32_t type = parameter_type(param);
  write_u32(type);
  write_u32(param.isoutput ? 1 : 0);
  write_text(param.name.c_str());
  write_text(metadata(param, "label"));
  write_text(metadata(param, "widget"));
  const bool valid = param.validdefault &&
      ((type >= 2 && type <= 5 && param.fdefault.size() >= 3) ||
       (type == 6 && !param.idefault.empty()) ||
       (type == 7 && !param.fdefault.empty()) ||
       (type == 8 && !param.sdefault.empty()));
  write_u32(valid ? 1 : 0);
  if (!valid) {
    return;
  }
  switch (type) {
    case 2: case 3: case 4: case 5:
      for (size_t i = 0; i < 3; ++i) {
        write_u32(std::bit_cast<uint32_t>(param.fdefault[i]));
      }
      break;
    case 6: write_u32(uint32_t(param.idefault.front())); break;
    case 7: write_u32(std::bit_cast<uint32_t>(param.fdefault.front())); break;
    case 8: write_text(param.sdefault.front().c_str()); break;
  }
}

}  // namespace
#endif

int osl_compile_stdio()
{
#ifndef WITH_OSL
  throw std::runtime_error("OSL compilation capability requires a worker built with WITH_CYCLES_OSL");
#else
#  ifdef _WIN32
  _setmode(_fileno(stdin), _O_BINARY);
  _setmode(_fileno(stdout), _O_BINARY);
#  endif
  const std::vector<uint8_t> request(std::istreambuf_iterator<char>{std::cin}, std::istreambuf_iterator<char>{});
  require(request.size() >= 8 && std::string_view(reinterpret_cast<const char *>(request.data()), 8) == "BAOSC001",
          "invalid OSL compiler request");
  Reader reader{Bytes(request).subspan(8)};
  const auto kind = reader.u32();
  const auto filename = reader.text();
  auto code = reader.text();
  reader.end();

  const auto shader_dir = std::filesystem::path(OIIO::Sysutil::this_program_path()).parent_path() / "shader";
  CompilerMessages messages;
  OSL::OSLQuery query;
  bool ok = false;
  if (kind == 0) {
    const auto stdlib = shader_dir / "stdcycles.h";
    require(std::filesystem::is_regular_file(stdlib) && std::filesystem::is_regular_file(shader_dir / "stdosl.h"),
            "OSL compilation capability is missing the worker's shader/stdcycles.h or shader/stdosl.h");
    std::vector<std::string> options{"-I" + shader_dir.string()};
    if (auto dir = std::filesystem::path(filename).parent_path(); !dir.empty()) {
      options.push_back("-I" + dir.string());
    }
    OSL::OSLCompiler compiler(&messages);
    std::string bytecode;
    ok = compiler.compile_buffer(code, bytecode, options, stdlib.string(), filename);
    code = std::move(bytecode);
    if (ok) {
      ok = query.open_bytecode(code);
    }
  }
  else if (kind == 1) {
    ok = query.open_bytecode(code);
  }
  else if (kind == 2) {
    ok = query.open(filename, shader_dir.string());
  }
  else {
    throw std::runtime_error("unknown OSL compiler request kind");
  }
  if (auto error = query.geterror(); !error.empty()) {
    messages(0, error);
  }

  std::cout.write("BAOSC001", 8);
  write_u32(ok ? 1 : 0);
  write_text(messages.text);
  write_text(ok ? std::string_view(code) : std::string_view{});
  write_u32(ok ? uint32_t(query.nparams()) : 0);
  if (ok) {
    for (const auto &parameter : query.parameters()) {
      write_parameter(parameter);
    }
  }
  require(bool(std::cout), "could not write OSL compiler reply");
  return 0;
#endif
}

}  // namespace ba
