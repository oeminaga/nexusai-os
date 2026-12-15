#!/usr/bin/env python3
"""Simple agent-like script that follows the user's selected action."""


def main() -> None:
    print("Choose action:")
    print("1) Calculate 3+3")
    print("2) Repeat your input")

    choice = input("Enter 1 or 2: ").strip()

    if choice == "1":
        result = 3 + 3
        print(f"3+3 = {result}")
    elif choice == "2":
        text = input("Enter text to repeat: ")
        print(text)
    else:
        print("Invalid choice. Please run again and choose 1 or 2.")


if __name__ == "__main__":
    main()
