#!/usr/bin/env ruby
# Copies the records (CSV) from the Tab5's card over USB, while lora_range runs:
#
#   ruby tools/lora_records.rb [--port /dev/ttyACM0] [--out DIR] [ls | beacon on | beacon off]
#
# Files that are already there with the same size are left out.
require 'fileutils'
require 'io/wait'
require 'optparse'

port, dir = '/dev/ttyACM0', 'lora-records'
OptionParser.new do |o|
  o.on('--port PORT') { |v| port = v }
  o.on('--out DIR') { |v| dir = v }
end.parse!
command = ARGV.join(' ')

def crc16(data)
  data.each_byte.inject(0xFFFF) do |crc, b|
    8.times.inject(crc ^ b << 8) { |c, _| (c & 0x8000 != 0 ? c << 1 ^ 0x1021 : c << 1) & 0xFFFF }
  end
end

# Without -hupcl, closing the port could restart the Tab5.
system('stty', '-F', port, 'raw', '-echo', '-hupcl', exception: true)
IO_PORT = File.open(port, 'r+b')
IO_PORT.sync = true

# Sends a command; the lines that start with @, until one starts with `last`.
def ask(command, last, wait: 5)
  IO_PORT.write("\n#{command}\n")
  lines, buf = [], +''
  loop do
    raise "no answer to #{command.inspect}: is lora_range running?" unless IO_PORT.wait_readable(wait)
    buf << IO_PORT.readpartial(65_536)
    while (line = buf.slice!(/\A.*\n/n))
      line = line[/@(ls|ls-end|get|get-end|d|error|beacon)\b.*/n]&.strip or next
      raise line if line.start_with?('@error')
      lines << line
      return lines if line.start_with?(last)
    end
  end
end

def get(name)
  first, *data, last = ask("get #{name}", '@get-end ').drop_while { |l| !l.start_with?('@get ') }
  bytes = data.map { |l| [l.delete_prefix('@d ')].pack('H*') }.join
  return bytes if bytes.bytesize == first.split[2].to_i && last.split[2].hex == crc16(bytes)
end

if command.start_with?('beacon')
  puts ask(command, '@beacon ').last
  exit
end
files = ask('ls', '@ls-end').grep(/\A@ls /).map { |l| l.split.then { |_, name, size| [name, size.to_i] } }
files.each { |name, size| puts "#{name} #{size}" } if command == 'ls'
exit if command == 'ls'
FileUtils.mkdir_p(dir)
failed = files.reject do |name, size|
  raise "bad name #{name.inspect}" unless name.match?(/\A[\w.~-]+\z/)
  path = File.join(dir, name)
  next true if File.size?(path).to_i == size && File.exist?(path)
  data = nil
  3.times { data ||= get(name) }
  next false unless data
  File.binwrite(path, data)
  puts "#{path} #{data.bytesize}"
  true
end
puts "#{files.size - failed.size}/#{files.size} in #{dir}"
abort "damaged on the way: #{failed.map(&:first).join(' ')}" unless failed.empty?
