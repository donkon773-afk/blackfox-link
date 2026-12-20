# BFCode plugin bf-system: состояние этого ПК (только чтение).
try {
    switch ($env:BFCODE_TOOL) {
        'sys_overview' {
            $os = Get-CimInstance Win32_OperatingSystem
            $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
            $up = (Get-Date) - $os.LastBootUpTime
            $total = $os.TotalVisibleMemorySize * 1KB
            $free = $os.FreePhysicalMemory * 1KB
            "ОС: $($os.Caption) $($os.Version) ($($os.OSArchitecture))"
            "ЦП: $($cpu.Name.Trim()) — ядер $($cpu.NumberOfCores), потоков $($cpu.NumberOfLogicalProcessors)"
            "ОЗУ: занято $(Size ($total - $free)) из $(Size $total) (свободно $(Size $free))"
            "Работает без перезагрузки: $([int]$up.TotalDays) д $($up.Hours) ч $($up.Minutes) мин"
            foreach ($g in (Get-CimInstance Win32_VideoController)) {
                "Видеокарта: $($g.Name) — драйвер $($g.DriverVersion)"
            }
            $pp = (powercfg /getactivescheme) 2>$null
            if ($pp) { "Схема питания: $($pp -replace '^.*\((.*)\).*$', '$1')" }
        }
        'top_processes' {
            $count = [int](Arg 'count' 15)
            $sort = [string](Arg 'sort' 'cpu')
            $cores = [Environment]::ProcessorCount
            $a = @{}
            foreach ($p in (Get-Process)) { try { $a[$p.Id] = $p.TotalProcessorTime.TotalMilliseconds } catch {} }
            Start-Sleep -Milliseconds 1000
            $rows = foreach ($p in (Get-Process)) {
                $cpu = 0.0
                try {
                    if ($a.ContainsKey($p.Id)) { $cpu = ($p.TotalProcessorTime.TotalMilliseconds - $a[$p.Id]) / 10.0 / $cores }
                } catch {}
                [pscustomobject]@{ Name = $p.ProcessName; Id = $p.Id; Cpu = [math]::Round($cpu, 1); MemMB = [math]::Round($p.WorkingSet64 / 1MB) }
            }
            $rows = if ($sort -eq 'mem') { $rows | Sort-Object MemMB -Descending } else { $rows | Sort-Object Cpu, MemMB -Descending }
            "Процессы (ЦП за 1 с, % от всех ядер; память — рабочий набор):"
            'ЦП %    Память МБ   PID     Имя'
            foreach ($r in ($rows | Select-Object -First $count)) { '{0,5}  {1,10}  {2,6}   {3}' -f $r.Cpu, $r.MemMB, $r.Id, $r.Name }
        }
        'listening_ports' {
            $names = @{}
            foreach ($p in (Get-Process)) { $names[$p.Id] = $p.ProcessName }
            $rows = Get-NetTCPConnection -State Listen -ErrorAction Stop |
                Sort-Object LocalPort, LocalAddress -Unique
            "Открытые для входящих TCP-порты:"
            'Порт    Адрес              PID     Программа'
            foreach ($r in $rows) {
                $n = if ($names.ContainsKey([int]$r.OwningProcess)) { $names[[int]$r.OwningProcess] } else { '?' }
                '{0,-7} {1,-18} {2,-7} {3}' -f $r.LocalPort, $r.LocalAddress, $r.OwningProcess, $n
            }
        }
        'gpu_status' {
            $smi = Get-Command nvidia-smi -ErrorAction SilentlyContinue
            if (-not $smi) { 'nvidia-smi не найден: видеокарт NVIDIA нет или драйвер не установлен.'; break }
            "GPU (индекс, имя, °C, загрузка %, память занято / всего МиБ, мощность Вт):"
            & nvidia-smi --query-gpu=index,name,temperature.gpu,utilization.gpu,memory.used,memory.total,power.draw --format=csv,noheader
            ''
            'Процессы на GPU:'
            $apps = & nvidia-smi --query-compute-apps=pid,process_name,used_memory --format=csv,noheader 2>$null
            if ($apps) { $apps } else { '  нет вычислительных процессов' }
        }
        'disk_space' {
            "Диски:"
            'Диск  Свободно      Всего       Свободно %  Метка'
            foreach ($d in (Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3')) {
                $pct = if ($d.Size) { [math]::Round(100.0 * $d.FreeSpace / $d.Size, 1) } else { 0 }
                '{0,-5} {1,-13} {2,-11} {3,8}%   {4}' -f $d.DeviceID, (Size $d.FreeSpace), (Size $d.Size), $pct, $d.VolumeName
            }
        }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}
