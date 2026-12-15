#!/usr/bin/env python3
import tkinter as tk
from tkinter import messagebox
from pathlib import Path


def save_name() -> None:
    first = first_name_var.get().strip()
    last = last_name_var.get().strip()

    if not first or not last:
        messagebox.showwarning("Missing data", "Please enter both name and last name.")
        return

    output_file = Path(__file__).resolve().parent / "names.txt"
    with output_file.open("a", encoding="utf-8") as f:
        f.write(f"{first} {last}\n")

    messagebox.showinfo("Saved", f"Saved to {output_file.name}")
    first_name_var.set("")
    last_name_var.set("")


app = tk.Tk()
app.title("Save Name")
app.geometry("340x190")
app.resizable(False, False)

first_name_var = tk.StringVar()
last_name_var = tk.StringVar()

tk.Label(app, text="Name:").pack(pady=(14, 2))
tk.Entry(app, textvariable=first_name_var, width=32).pack()

tk.Label(app, text="Last name:").pack(pady=(10, 2))
tk.Entry(app, textvariable=last_name_var, width=32).pack()

tk.Button(app, text="Save", width=12, command=save_name).pack(pady=16)

app.mainloop()
